//! Movie export: H.264 (`craft_video::h264`), HEVC (`craft_video::hevc`) and AV1 (`craft_video::av1`)
//! → MP4 (+ AAC), ProRes and uncompressed `raw ` → MOV (+ PCM), muxed by
//! craft-media's ISO BMFF / QuickTime writer.

#[cfg(not(target_arch = "wasm32"))]
mod aac_worker;
mod even;
pub(crate) mod fragment;
mod link_manifest;
#[cfg(not(target_arch = "wasm32"))]
mod matched;
mod period_packets;
mod plane_runs;
pub(crate) mod priors;
mod prores_slices;
mod raw_holds;
mod rows;
mod surface;
mod vfr;

use std::borrow::Cow;
use std::io::Write;
use std::sync::Arc;

use craft_media::isobmff::{Brand, CodecConfig, ColorInfo, FieldInfo, FourCc, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use craft_video::prores::{ChromaFormat, Frame};
use effectcraft_project::render_queue::{AudioFormat, Channels, FieldRender, H264Preset, OutputFormat, OutputModule, ProResProfile, ResizeQuality};
use effectcraft_project::{BitDepth, Comp, ProjectSettings};
use effectcraft_raster::yuv::surface::Format as SurfaceFormat;
use effectcraft_raster::yuv::{BLOCK, Codes420, Frame420, Planes, Yuv420, luma_chroma};
use effectcraft_render::color::PxRect;
use effectcraft_time::{FrameRate, Tick};
use rayon::prelude::*;
use web_time::Instant;

pub(crate) use period_packets::ReplayCodec;
pub(crate) use surface::ByteSurface;

use crate::kept::{Runs, Stream, StreamPlan};
use crate::out::{Broadcast, Out};
use crate::pipeline::{Beside, Stage};
use crate::reuse::Reuse;
use crate::{Cx, ExportError, Report, Result, State, wants_audio};

fn enc(e: impl std::fmt::Display) -> ExportError {
    ExportError::Encode(e.to_string())
}
fn mux_err(e: impl std::fmt::Display) -> ExportError {
    ExportError::Io(e.to_string())
}

/// What a render's frames are, as ITU-T H.273 code points, for the `colr` box and the encoders'
/// own colour description. The matrix is BT.709, the one every encoder here converts with
/// (`Yuv420::convert` and `rgba_to_yuv_10` use the 0.2126/0.7152/0.0722
/// luma). Primaries and transfer follow the render path (`Pipe::output`): only a working space
/// converts to the output space, so unmanaged frames pass through. sRGB output keeps transfer 1
/// rather than 13 (#340), and an alpha matte is not in the output space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Codes {
    pub(crate) primaries: u8,
    pub(crate) transfer: u8,
    pub(crate) matrix: u8,
}

pub(crate) fn output_codes(settings: &ProjectSettings, channels: Channels) -> Codes {
    use effectcraft_project::ColorSpace as Space;
    let output = settings.working_space.and(settings.output_space).filter(|_| channels != Channels::Alpha);
    let (primaries, transfer) = match output {
        None | Some(Space::Srgb | Space::Rec709) => (1, 1),
        Some(Space::Rec2020) => (9, 1),
        Some(Space::DisplayP3) => (12, 13),
        Some(Space::Rec2100Pq) => (9, 16),
        Some(Space::Rec2100Hlg) => (9, 18),
        // H.273 has no code for the ACES primaries: unspecified, in linear light.
        Some(Space::AcesCg | Space::Aces2065) => (2, 8),
    };
    Codes { primaries, transfer, matrix: 1 }
}

/// Tag a video [`SampleEntry`] with the limited-range (16–235 luma, as every encoder here
/// writes) `colr` (nclx) box for `c` (#2879). Without it a re-import falls back to the
/// container's resolution-based `default_matrix` — BT.601 below 1024×577 — and shifts the
/// colours (pure red came back as [232,0,1]).
pub(crate) fn tag_nclx_limited(entry: &mut SampleEntry, c: Codes) {
    if let Some(v) = entry.video.as_mut() {
        v.color = Some(ColorInfo::Nclx { primaries: c.primaries.into(), transfer: c.transfer.into(), matrix: c.matrix.into(), full_range: false });
    }
}

#[derive(Clone)]
pub(crate) struct Packet {
    pub(crate) data: Vec<u8>,
    pub(crate) key: bool,
    /// pts − dts in the track timescale.
    pub(crate) cto: i32,
}

/// Negotiate once per job. Only deep renders going to a 10- or 12-bit encoder bypass
/// RGBA8. Keep 8-bpc renders byte-compatible even with a Main 10 profile.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Input {
    Rgba8,
    /// 4:2:0 planes, converted on the render threads or by the accelerator.
    Yuv420(Yuv420),
    /// 10-bit 4:2:0 planes straight from a deep render.
    Main10 {
        share_with_gop: bool,
    },
    /// Only 8-bpc renders may enter through the packed CPU compositor.
    ByteSurface(ByteSurface),
    Surface {
        format: SurfaceFormat,
        lease: bool,
    },
    ProRes(ChromaFormat),
}

pub(crate) fn encode_gop_frame(enc: &mut dyn VideoEncoder, px: &Pixels, k: u64) -> Result<(Vec<Packet>, usize)> {
    enc.encode(px, k).map(gop_packets)
}

fn gop_packets(packets: Vec<Packet>) -> (Vec<Packet>, usize) {
    let bytes = packets.capacity() * size_of::<Packet>() + packets.iter().map(|p| p.data.capacity()).sum::<usize>();
    (packets, bytes)
}

/// A frame for the movie encoder.
pub(crate) enum Pixels {
    Rgba(Vec<u8>),
    ByteSurface(ByteSurface, Vec<u8>),
    /// Mean-colour planes and full-resolution coverage for the VP9 pair.
    Vp9Alpha(Planes<u8>, Vec<u8>),
    Surface(SurfaceFormat, Vec<u8>),
    Mapped(effectcraft_render::SurfaceLease),
    Yuv420(Yuv420, Frame420),
    /// One packed picture shared by independent encoders in the same GOP scheduler pass.
    Held420(Arc<Frame420>),
    /// The HEVC cache can keep the packed planes without retaining the float render.
    Hevc10(Arc<Planes<u16>>),
    ProRes(craft_video::prores::Result<Frame>),
}

impl Input {
    /// GPU accelerators may still return their native three planes. A CPU
    /// retry must retain the original float conversion for deep sources.
    pub(crate) fn planar(self) -> Self {
        match self {
            Self::ByteSurface(layout) => Self::Yuv420(layout.codes().into()),
            Self::Surface { format: SurfaceFormat::Nv12 { .. }, .. } => Self::Yuv420(Yuv420::default()),
            Self::Surface { format: SurfaceFormat::P010Le, .. } => Self::Main10 { share_with_gop: false },
            other => other,
        }
    }

    pub(crate) fn pack(self, job: &Cx, comp: &Comp, img: &effectcraft_raster::Image, channels: Channels, w: u32, h: u32) -> Pixels {
        // A compositor fallback already has the final float picture. Flatten
        // RGB and fit to codec dimensions in the same bounded runs.
        // Match Cx::pixels' resolved render depth while
        // retaining the negotiated mode for later holds and patches.
        let depth = job.project.settings.bit_depth;
        if let Self::Yuv420(to) = self
            && channels == Channels::Rgb
            && (to.codes != Codes420::Ten || depth == BitDepth::Bpc8)
        {
            let from_float = Yuv420 { dither: depth != BitDepth::Bpc8, ..to };
            if let Some(frame) = from_float.over_movie_fitted(img, comp.background, w, h) {
                return Pixels::Yuv420(to, frame);
            }
        }
        let source = crate::deep::Source { img, channels, mode: job.output.alpha_mode, bg: comp.background };
        match self {
            Self::Rgba8 | Self::Yuv420(_) => self.of_rgba8(job.pixels(img, comp, channels, w, h), w, h),
            Self::Main10 { share_with_gop } => {
                let (w, h) = (w as usize, h as usize);
                let chroma = w.div_ceil(2) * h.div_ceil(2);
                let mut p = Planes { y: vec![0; w * h], u: vec![0; chroma], v: vec![0; chroma] };
                source.pack::<2, 2>(w, &mut p.y, &mut p.u, &mut p.v);
                if share_with_gop && job.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu) {
                    Pixels::Hevc10(Arc::new(p))
                } else {
                    Pixels::Yuv420(Codes420::Ten.into(), Frame420::Bits10(p))
                }
            }
            Self::ByteSurface(layout) => {
                // Auto and GPU retries can return floats even at 8 bpc. Keep the
                // byte rounding and a patchable result across the next window.
                if channels == Channels::Rgb
                    && let Some(bytes) = layout.pack_over(img, comp.background, w, h)
                {
                    Pixels::ByteSurface(layout, bytes)
                } else {
                    self.of_rgba8(job.pixels(img, comp, channels, w, h), w, h)
                }
            }
            Self::Surface { format, .. } => {
                if channels == Channels::Rgb
                    && let Some(bytes) = surface::pack(img, comp.background, format, w, h)
                {
                    Pixels::Surface(format, bytes)
                } else {
                    self.planar().pack(job, comp, img, channels, w, h)
                }
            }
            Self::ProRes(chroma) => Pixels::ProRes(source.prores(w, h, chroma)),
        }
    }

    /// The input made from finished 8-bit pixels.
    pub(crate) fn of_rgba8(self, px: Vec<u8>, w: u32, h: u32) -> Pixels {
        match self {
            Self::ByteSurface(layout) => match layout.pack(&px, w, h) {
                Some(bytes) => Pixels::ByteSurface(layout, bytes),
                None => self.planar().of_rgba8(px, w, h),
            },
            Self::Yuv420(to) => Pixels::Yuv420(to, to.convert(&px, w as usize, h as usize)),
            _ => Pixels::Rgba(px),
        }
    }
}

impl Pixels {
    /// The same planes for another frame, where they are shared ones.
    pub(crate) fn share(&self) -> Option<Self> {
        match self {
            Pixels::Held420(planes) => Some(Pixels::Held420(Arc::clone(planes))),
            Pixels::Hevc10(planes) => Some(Pixels::Hevc10(Arc::clone(planes))),
            _ => None,
        }
    }

    /// The RGBA bytes, taken when nothing else holds the frame.
    fn into_rgba(self: Arc<Self>) -> Option<Vec<u8>> {
        match Arc::try_unwrap(self) {
            Ok(Pixels::Rgba(rgba)) => Some(rgba),
            Err(shared) => match &*shared {
                Pixels::Rgba(rgba) => Some(rgba.clone()),
                _ => None,
            },
            Ok(_) => None,
        }
    }

    /// The 4:2:0 planes of a `w`×`h` frame for an encoder of `bits` (8 or 10).
    pub(crate) fn planes(&self, bits: u8, w: u32, h: u32) -> Result<Cow<'_, Frame420>> {
        let frame = match self {
            Pixels::Yuv420(_, frame) => Cow::Borrowed(frame),
            Pixels::Held420(frame) => Cow::Borrowed(frame.as_ref()),
            Pixels::Rgba(rgba) => {
                let to = Yuv420::from(if bits > 8 { Codes420::Ten } else { Codes420::Eight });
                Cow::Owned(to.convert(rgba, w as usize, h as usize))
            }
            Pixels::Vp9Alpha(..) | Pixels::ByteSurface(..) | Pixels::Surface(..) | Pixels::Mapped(_) | Pixels::Hevc10(_) | Pixels::ProRes(_) => {
                return Err(planes_mismatch());
            }
        };
        if matches!(*frame, Frame420::Bits10(_)) == (bits > 8) { Ok(frame) } else { Err(planes_mismatch()) }
    }
}

/// Write full chroma cells straight into a copy of the previous picture. The source
/// rows are packed to the patch width, but the destination strides belong to the canvas.
pub(crate) fn patch_420_8(old: &Planes<u8>, part: &[u8], rect: PxRect, w: u32) -> Option<Planes<u8>> {
    let mut out = old.clone();
    write_420_8(&mut out, part, rect, w)?;
    Some(out)
}

fn write_420_8(out: &mut Planes<u8>, part: &[u8], rect: PxRect, w: u32) -> Option<()> {
    let PxRect { x0, y0, x1, y1 } = rect;
    if [x0, y0, x1, y1].iter().any(|n| !n.is_multiple_of(2)) || x0 >= x1 || y0 >= y1 || x1 > w {
        return None;
    }
    let (w, cw) = (w as usize, w.div_ceil(2) as usize);
    let (x, pw) = (x0 as usize, (x1 - x0) as usize);
    let (top, end) = (y0 as usize, y1 as usize);
    let bytes = pw.checked_mul(8)?;
    if part.len() != bytes.checked_mul((end - top) / 2)? || end.checked_mul(w)? > out.y.len() {
        return None;
    }
    let y = out.y[top * w..end * w].par_chunks_exact_mut(2 * w);
    let chroma = top / 2 * cw..end / 2 * cw;
    let u = out.u.get_mut(chroma.clone())?.par_chunks_exact_mut(cw);
    let v = out.v.get_mut(chroma)?.par_chunks_exact_mut(cw);
    y.zip(u.zip(v)).zip(part.par_chunks_exact(bytes)).for_each(|((y, (u, v)), rgba)| {
        effectcraft_raster::yuv::rgba_to_yuv420_pair(rgba, &mut y[x..], w, &mut u[x / 2..], &mut v[x / 2..]);
    });
    Some(())
}

/// The caller owns one copy of the previous picture for all dirty regions.
fn patch_planes(out: &mut Frame420, to: Yuv420, part: &[u8], rect: PxRect, w: u32) -> Option<()> {
    fn planes<T: Copy>(frame: &mut Planes<T>, new: &Planes<T>, rect: PxRect, w: u32) {
        let half = PxRect { x0: rect.x0 / 2, y0: rect.y0 / 2, x1: rect.x1.div_ceil(2), y1: rect.y1.div_ceil(2) };
        crate::pipeline::patch(&mut frame.y, &new.y, rect, w, 1);
        crate::pipeline::patch(&mut frame.u, &new.u, half, w.div_ceil(2), 1);
        crate::pipeline::patch(&mut frame.v, &new.v, half, w.div_ceil(2), 1);
    }
    let new = to.convert(part, (rect.x1 - rect.x0) as usize, (rect.y1 - rect.y0) as usize);
    match (out, &new) {
        (Frame420::Bits8(old), Frame420::Bits8(new)) => planes(old, new, rect, w),
        (Frame420::Bits10(old), Frame420::Bits10(new)) => planes(old, new, rect, w),
        _ => return None,
    }
    Some(())
}

impl crate::pipeline::Picture for Pixels {
    type History = crate::prior::Probe;
    type Packing = Input;

    fn crop_patches(input: Input) -> bool {
        matches!(input, Input::Rgba8 | Input::ByteSurface(_) | Input::Yuv420(Yuv420 { dither: false, .. }))
    }

    fn from_bytes(input: Input, rgba: Vec<u8>, (w, h): (u32, u32)) -> Self {
        input.of_rgba8(rgba, w, h)
    }

    fn from_rows(input: Input, rows: &effectcraft_render::ByteRows<'_>, size: (u32, u32)) -> Option<Self> {
        match input {
            Input::Yuv420(to) if to.codes == Codes420::EightMean => rows::pack_mean(to, rows, size),
            _ => rows::pack(input, rows, size),
        }
    }

    fn from_byte_image(input: Input, img: &effectcraft_raster::Image, bg: [f32; 3], (w, h): (u32, u32)) -> Option<Self> {
        if (img.width, img.height) != (w, h) {
            return None;
        }
        match input {
            Input::Yuv420(to) if !to.dither => Some(Pixels::Yuv420(to, to.over_movie_fitted(img, bg, w, h)?)),
            Input::ByteSurface(layout) => Some(Pixels::ByteSurface(layout, layout.pack_over(img, bg, w, h)?)),
            _ => None,
        }
    }

    fn packed_rgba(&self) -> Option<&[u8]> {
        match self {
            Pixels::Rgba(bytes) => Some(bytes),
            _ => None,
        }
    }

    fn patch_frame(self: &Arc<Self>, part: Vec<u8>, rect: PxRect, size: (u32, u32), k: u64, history: &mut Self::History) -> Option<Arc<Self>> {
        if !matches!(self.as_ref(), Pixels::Yuv420(..)) {
            *history = Self::History::default();
        } else if history.enabled() {
            return history.patch(self, part, rect, size, k);
        }
        self.patched(&part, rect, size.0).map(Arc::new)
    }

    fn patched_parts(&self, parts: Vec<(PxRect, Vec<u8>)>, w: u32) -> Option<Self> {
        match self {
            Pixels::Rgba(rgba) => rgba.patched_parts(parts, w).map(Pixels::Rgba),
            Pixels::ByteSurface(layout, old) => {
                // Keep the submitted surface immutable. All disjoint regions
                // of this transition share one copy and the same UV origin.
                let mut bytes = old.clone();
                for (rect, part) in parts {
                    layout.write(&mut bytes, &part, rect, w)?;
                }
                Some(Pixels::ByteSurface(*layout, bytes))
            }
            Pixels::Yuv420(to, frame) => {
                let mut out = frame.clone();
                for (rect, part) in parts {
                    if let (Codes420::Eight, Frame420::Bits8(planes)) = (to.codes, &mut out) {
                        write_420_8(planes, &part, rect, w)?;
                    } else {
                        patch_planes(&mut out, *to, &part, rect, w)?;
                    }
                }
                Some(Pixels::Yuv420(*to, out))
            }
            _ => None,
        }
    }

    fn patched(&self, part: &[u8], rect: PxRect, w: u32) -> Option<Self> {
        match self {
            Pixels::Rgba(rgba) => rgba.patched(part, rect, w).map(Pixels::Rgba),
            Pixels::ByteSurface(layout, old) => layout.patch(old, part, rect, w).map(|bytes| Pixels::ByteSurface(*layout, bytes)),
            Pixels::Yuv420(to, frame) => {
                if let (Codes420::Eight, Frame420::Bits8(old)) = (to.codes, frame)
                    && let Some(out) = patch_420_8(old, part, rect, w)
                {
                    return Some(Pixels::Yuv420(*to, Frame420::Bits8(out)));
                }
                let mut patched = frame.clone();
                patch_planes(&mut patched, *to, part, rect, w)?;
                Some(Pixels::Yuv420(*to, patched))
            }
            Pixels::Held420(_) | Pixels::Vp9Alpha(..) | Pixels::Surface(..) | Pixels::Mapped(_) | Pixels::Hevc10(_) | Pixels::ProRes(_) => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use crate::webm_av1::fanout::Mp4Mirror;
#[cfg(target_arch = "wasm32")]
type Mp4Mirror = Out<'static>;

/// Only the software AV1 encoder exposes its WebM CodecPrivate. The muxes
/// observe samples in MP4 write order, never in parallel GOP completion order.
pub(crate) trait Av1Muxes: Send {
    // Identical MP4s share the entire byte stream, including audio and
    // backpatches. Other containers only observe video packets.
    // Admit both containers in queue order before the first MP4 write.
    fn start(&mut self, job: &Cx, av1c: Option<&[u8]>) -> Vec<Mp4Mirror>;
    fn finish_copies(&mut self, _copies: Vec<Mp4Mirror>, _bytes: u64) {}

    fn sample(&mut self, job: &Cx, packet: WriteSample<'_>, window: &crate::admission::Window<'_>);
}

pub(crate) trait VideoEncoder: Send {
    /// Affirmative transport evidence after an external encoder error only.
    fn no_input_dispatched(&self) -> bool {
        false
    }

    fn webm_private(&self) -> Option<Vec<u8>> {
        None
    }
    fn sample_entry(&self) -> SampleEntry;
    fn input(&self, depth: BitDepth) -> Input;
    /// Only immediate, closed groups with no rate history may be replayed in this movie.
    fn replay_codec(&self, _keyint: u32, _depth: BitDepth) -> Option<ReplayCodec> {
        None
    }
    /// Only before any submission. Opt in if the encoder can be made
    /// equivalent to a fresh one constructed for a shorter initial run.
    fn shorten_unstarted(&mut self, _end: u64) -> bool {
        false
    }
    /// This encoder will see at most one complete group on the scheduled grid.
    fn single_gop(&mut self, _keyint: u64) {}
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>>;
    /// Independent samples only. Take the input storage if it can become
    /// the packet itself. A refusal must leave the picture intact.
    fn take_sample(&self, _pixels: &mut Arc<Pixels>) -> Option<Packet> {
        None
    }
    /// Preserve allocation identity through serial submissions.
    fn encode_shared(&mut self, pixels: &Arc<Pixels>, index: u64, hints: Option<&priors::Priors>) -> Result<Vec<Packet>> {
        match hints {
            Some(_) => self.encode_with_priors(pixels, index, hints),
            None => self.encode(pixels, index),
        }
    }
    /// Advice is scoped to this input, before any reordering. Ignoring it is always valid.
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, _hints: Option<&priors::Priors>) -> Result<Vec<Packet>> {
        self.encode(pixels, index)
    }
    fn flush(&mut self) -> Result<Vec<Packet>>;
    /// Edit-list media start (B-frame delay) in the track timescale.
    fn media_start(&self) -> Option<i64> {
        None
    }
}

/// AV1 can replay even a one-picture tail. Under round-robin scheduling
/// only the first groups beyond the initial wave can revisit a lane. With
/// dynamic assignment this is just a storage heuristic, never a replay proof.
pub(crate) fn trim_av1_caches<E>(encoders: &mut [E], frames: std::ops::Range<u64>, keyint: u32, disable: impl FnMut(&mut E)) {
    let interval = u64::from(keyint);
    if interval == 0 || frames.is_empty() || !frames.start.is_multiple_of(interval) {
        return;
    }
    let groups = (frames.end - frames.start).div_ceil(interval);
    let returning = groups.saturating_sub(encoders.len() as u64).min(encoders.len() as u64);
    encoders[returning as usize..].iter_mut().for_each(disable);
}

/// Gops::batch assigns full groups j, j+n, ... to lane j. A partial tail
/// cannot consume the HEVC cache. Leave the absolute end of eligible runs alone.
fn trim_gop_caches(format: OutputFormat, encoders: &mut [Box<dyn VideoEncoder + '_>], frames: std::ops::Range<u64>, keyint: u32) {
    let interval = u64::from(keyint);
    if format == OutputFormat::Av1 {
        trim_av1_caches(encoders, frames, keyint, |encoder| encoder.single_gop(interval));
        return;
    }
    if format != OutputFormat::Hevc || interval == 0 || frames.is_empty() {
        return;
    }
    // A fresh shot may start off the movie grid. HEVC's local replay cache
    // indexes a predictor with absolute frame number modulo keyint.
    if !frames.start.is_multiple_of(interval) {
        for encoder in encoders {
            encoder.single_gop(interval);
        }
        return;
    }
    let full = (frames.end - frames.start) / interval;
    let lanes = encoders.len() as u64;
    for (j, encoder) in encoders.iter_mut().enumerate() {
        if j as u64 + lanes >= full {
            encoder.single_gop(interval);
        }
    }
}

struct H264 {
    enc: craft_video::h264::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    codes: Codes,
    /// Pictures accepted by this encoder run, which can be only part of the movie.
    taken: u64,
}

fn h264_config(
    w: u32,
    h: u32,
    rate: FrameRate,
    om: &OutputModule,
    codes: Codes,
    threads: Option<usize>,
    preset: H264Preset,
) -> craft_video::h264::EncoderConfig {
    let mut cfg = craft_video::h264::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.format = craft_video::h264::PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.keyint = om.keyint(rate.as_f64());
    let kbps = om.bitrate_kbps.max(100);
    cfg.rate = craft_video::h264::RateControl::Vbr { target_kbps: kbps, max_kbps: kbps.saturating_add(kbps / 2) };
    cfg.color = craft_video::h264::ColorConfig { primaries: codes.primaries, transfer: codes.transfer, matrix: codes.matrix, full_range: false };
    use craft_video::h264::Preset;
    cfg.preset = match preset {
        H264Preset::Speed => {
            cfg.bframes = 0;
            Preset::Speed
        }
        H264Preset::Balanced | H264Preset::Auto => Preset::Balanced,
        H264Preset::Quality => Preset::Quality,
    };
    if let Some(threads) = threads {
        // craft-video uses a private pool. Pin its old automatic slice layout
        // (one per four macroblock rows, capped at available cores) since
        // changing slice boundaries also changes prediction and deblocking.
        cfg.slices = crate::preset::slices(h);
        cfg.threads = threads;
    }
    cfg
}

impl H264 {
    fn open(cfg: craft_video::h264::EncoderConfig, rate: FrameRate, codes: Codes) -> Result<H264> {
        let (w, h) = (cfg.width, cfg.height);
        let enc = craft_video::h264::Encoder::new(cfg).map_err(enc)?;
        Ok(H264 { enc, w, h, rate, codes, taken: 0 })
    }
    fn packets(&self, ps: Vec<craft_video::h264::Packet>) -> Vec<Packet> {
        ps.into_iter().map(|p| Packet { data: p.data, key: p.keyframe, cto: (p.pts - p.dts) as i32 }).collect()
    }
}

impl VideoEncoder for H264 {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = craft_media::isobmff::AvcConfig::parse(&self.enc.avcc()).unwrap_or_else(|_| {
            let (sps, pps) = self.enc.sps_pps();
            craft_media::isobmff::AvcConfig::new(vec![sps], vec![pps], 4)
        });
        let mut entry = SampleEntry::avc(cfg, self.w as u16, self.h as u16);
        tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, _: BitDepth) -> Input {
        Input::Yuv420(Yuv420::default())
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        let frame = pixels.planes(8, self.w, self.h)?;
        let Frame420::Bits8(p) = &*frame else { return Err(planes_mismatch()) };
        let (w, cw) = (self.w as usize, (self.w as usize).div_ceil(2));
        let frame = craft_video::h264::YuvFrame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: cw };
        let ps = self.enc.try_encode(&frame, index as i64 * self.rate.den).map_err(enc)?;
        self.taken += 1;
        Ok(self.packets(ps))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        let ps = self.enc.flush();
        let mut ps = self.packets(ps);
        // With no second timestamp the encoder can't infer the reorder delay. The track
        // edit still skips that interval, even when this run is the entire movie.
        if let (1, Some(delay)) = (self.taken, self.media_start()) {
            ps.iter_mut().for_each(|p| p.cto = delay as i32);
        }
        Ok(ps)
    }
    fn media_start(&self) -> Option<i64> {
        (self.enc.delay() > 0).then_some(self.rate.den)
    }
}

/// An encoder was handed planes of another depth than it asked for.
pub(crate) fn planes_mismatch() -> ExportError {
    ExportError::Unsupported("this encoder takes 4:2:0 frames of another depth".into())
}

/// Mark a QuickTime sample entry when its rows still represent two fields. An odd top crop or
/// padding swaps the field at the first stored row because the frames are woven before Crop.
fn tag_fields(entry: &mut SampleEntry, fields: FieldRender, top: i32) {
    let upper = match fields {
        FieldRender::Off => return,
        FieldRender::UpperFirst => true,
        FieldRender::LowerFirst => false,
    };
    let upper = upper != (top % 2 != 0);
    if let CodecConfig::Unknown { raw, .. } = &mut entry.codec {
        // Apple TN2162: rows stored woven in spatial order use detail 9 when the first row's
        // field is earlier and 14 when it is later. The raw sample entry is written verbatim.
        let detail = if upper { 9 } else { 14 };
        raw.extend_from_slice(&[0, 0, 0, 10, b'f', b'i', b'e', b'l', 2, detail]);
    } else if let Some(v) = entry.video.as_mut() {
        // Preserve the ProRes container convention. This does not change the codec's scan mode.
        v.field_info = Some(FieldInfo { fields: 2, detail: if upper { 1 } else { 6 } });
    }
}

// ProRes is intra-only with no delay. Do not retain a packet if the
// encoder ever starts buffering, splitting or reordering samples.
fn independent_sample(packets: &[Packet]) -> bool {
    matches!(packets, [Packet { key: true, cto: 0, .. }])
}

struct ProRes {
    enc: craft_video::prores::Encoder,
    share_slices: bool,
    profile: craft_video::prores::Profile,
    w: u32,
    h: u32,
    alpha: bool,
    colr: ColorInfo,
}

/// The `colr` atom of a ProRes render ([`output_codes`]). MOV uses QuickTime's `nclc`, which has
/// no range flag; ProRes frames are limited range.
fn prores_colr(c: Codes) -> ColorInfo {
    ColorInfo::Nclc { primaries: c.primaries.into(), transfer: c.transfer.into(), matrix: c.matrix.into() }
}

fn prores_profile(p: ProResProfile) -> craft_video::prores::Profile {
    use craft_video::prores::Profile;
    match p {
        ProResProfile::Proxy => Profile::Proxy,
        ProResProfile::Lt => Profile::Lt,
        ProResProfile::Standard => Profile::Standard,
        ProResProfile::Hq => Profile::Hq,
        ProResProfile::P4444 => Profile::P4444,
        ProResProfile::P4444Xq => Profile::P4444Xq,
    }
}

impl ProRes {
    fn new(w: u32, h: u32, profile: ProResProfile, channels: Channels, colr: ColorInfo) -> ProRes {
        let profile = prores_profile(profile);
        let alpha = channels == Channels::Rgba;
        let mut cfg = craft_video::prores::EncoderConfig::new(profile, w, h);
        cfg.encode_alpha = alpha;
        // The frame header carries the same H.273 codes as the `colr` atom, so readers that trust
        // either one agree.
        if let ColorInfo::Nclc { primaries, transfer, matrix } = colr {
            let code = |c| u8::try_from(c).unwrap_or(2);
            cfg.color = craft_video::prores::ColorInfo { primaries: code(primaries), transfer: code(transfer), matrix: code(matrix) };
        }
        let share_slices = crate::switch::Exact::ProResSlices.on();
        ProRes { enc: craft_video::prores::Encoder::with_config(cfg), share_slices, profile, w, h, alpha, colr }
    }
    fn chroma(&self) -> ChromaFormat {
        match self.profile {
            craft_video::prores::Profile::P4444 | craft_video::prores::Profile::P4444Xq => ChromaFormat::Yuv444,
            _ => ChromaFormat::Yuv422,
        }
    }

    fn pack_rgba8(&self, rgba: &[u8], probe_rows: bool) -> Result<Frame> {
        let chroma = self.chroma();
        let mut fr = Frame::new(self.w, self.h, chroma, 10, self.alpha).map_err(enc)?;
        let (w, h) = (self.w as usize, self.h as usize);
        let full = chroma == ChromaFormat::Yuv444;
        let cw = if full { w } else { w.div_ceil(2) };
        if probe_rows
            && let Some(rows) = priors::conversion_rows(rgba, (self.w, self.h))
            && fr.y.len() == w * h
            && fr.cb.len() == cw * h
            && fr.cr.len() == cw * h
        {
            // 4:2:2 and 4:4:4 have no vertical taps. Convert the representative row
            // and the unmatched middle together, using the ordinary row kernel.
            let span = |stride: usize| rows.start * stride..rows.end * stride;
            let alpha = fr.alpha.as_deref_mut().map(|a| &mut a[span(w)]);
            rgba_to_yuv_10(&rgba[span(w * 4)], (w, rows.len()), full, &mut fr.y[span(w)], &mut fr.cb[span(cw)], &mut fr.cr[span(cw)], alpha);
            // conversion_rows compared whole RGBA rows, including coverage.
            let colour = [(&mut fr.y, w), (&mut fr.cb, cw), (&mut fr.cr, cw)];
            for (plane, stride) in colour.into_iter().chain(fr.alpha.iter_mut().map(|a| (a, w))) {
                let first = rows.start * stride;
                for row in (0..rows.start).chain(rows.end..h) {
                    plane.copy_within(first..first + stride, row * stride);
                }
            }
            log::debug!(target: "effectcraft_export", "prores prior verified_rows={} converted_rows={}", h - rows.len(), rows.len());
        } else {
            rgba_to_yuv_10(rgba, (w, h), full, &mut fr.y, &mut fr.cb, &mut fr.cr, fr.alpha.as_deref_mut());
        }
        Ok(fr)
    }
}

impl VideoEncoder for ProRes {
    fn sample_entry(&self) -> SampleEntry {
        let mut entry = SampleEntry::prores(FourCc(self.profile.fourcc()), self.w as u16, self.h as u16);
        if let Some(v) = entry.video.as_mut() {
            v.color = Some(self.colr.clone());
        }
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if depth == BitDepth::Bpc8 { Input::Rgba8 } else { Input::ProRes(self.chroma()) }
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        self.encode_with_priors(pixels, index, None)
    }
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, hints: Option<&priors::Priors>) -> Result<Vec<Packet>> {
        if self.share_slices
            && let Some(data) = prores_slices::encode(self, pixels)
        {
            return Ok(vec![Packet { data, key: true, cto: 0 }]);
        }
        let converted;
        let frame = match pixels {
            Pixels::ProRes(frame) => frame.as_ref().map_err(enc)?,
            Pixels::Rgba(rgba) => {
                let probe = hints.is_some_and(|p| p.index == index && p.size == (self.w, self.h) && p.repeated_rows.is_some());
                converted = self.pack_rgba8(rgba, probe)?;
                &converted
            }
            _ => return Err(enc("unexpected ProRes input")),
        };
        let data = self.enc.encode(frame).map_err(enc)?;
        Ok(vec![Packet { data, key: true, cto: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

// Only for the limited-range codes below (nominally 64..=960). In this range adding
// half a unit before truncation agrees with round(), even just below a half step.
// This does not hold for arbitrary positive floats, e.g. the float just below 0.5.
fn prores_sample(code: f32) -> u16 {
    debug_assert!((1.0..=1024.0).contains(&code));
    effectcraft_raster::whole((code + 0.5).clamp(4.0, 1019.0)) as u16
}

/// BT.709 limited-range 10-bit 4:2:2 (horizontal chroma average) or 4:4:4 from RGBA8.
/// The chroma differences of a block stay on the stack until its samples are made.
fn rgba_to_yuv_10(rgba: &[u8], (w, h): (usize, usize), full_chroma: bool, y: &mut [u16], cb: &mut [u16], cr: &mut [u16], alpha: Option<&mut [u16]>) {
    let cw = if full_chroma { w } else { w.div_ceil(2) };
    let n = if full_chroma { BLOCK } else { BLOCK / 2 };
    debug_assert!(y.len() >= w * h && rgba.len() >= w * h * 4);
    let convert = |row: usize, (yr, cbr, crr): (&mut [u16], &mut [u16], &mut [u16]), mut alpha: Option<&mut [u16]>| {
        let src = rgba[row * w * 4..(row + 1) * w * 4].as_chunks::<4>().0;
        let blocks = src.chunks(BLOCK).zip(yr.chunks_mut(BLOCK)).zip(cbr.chunks_mut(n).zip(crr.chunks_mut(n)));
        for (i, ((px, y), (cb, cr))) in blocks.enumerate() {
            // The last pixel of an odd 4:2:2 row is averaged with itself.
            let padded;
            let pixels = match px.first_chunk::<BLOCK>() {
                Some(block) => block,
                None => {
                    padded = std::array::from_fn(|i| px[i.min(px.len() - 1)]);
                    &padded
                }
            };
            let mut luma = [0; BLOCK];
            let [u, v] = luma_chroma(pixels, &mut luma, |l| prores_sample(64.0 + 876.0 * l));
            y.copy_from_slice(&luma[..px.len()]);
            // Use the same block while it is hot. Never emit padded coverage.
            if let Some(a) = alpha.as_deref_mut() {
                for (d, s) in a[i * BLOCK..].iter_mut().zip(px) {
                    *d = ((u32::from(s[3]) * 1023 + 127) / 255) as u16;
                }
            }
            for (out, c) in [(cb, u), (cr, v)] {
                if full_chroma {
                    for (o, c) in out.iter_mut().zip(c) {
                        *o = prores_sample(512.0 + 896.0 * c);
                    }
                } else {
                    for (o, [a, b]) in out.iter_mut().zip(c.as_chunks::<2>().0) {
                        *o = prores_sample(512.0 + 896.0 * ((a + b) * 0.5));
                    }
                }
            }
        }
    };
    let rows = (y.par_chunks_mut(w), cb.par_chunks_mut(cw), cr.par_chunks_mut(cw)).into_par_iter();
    if let Some(a) = alpha {
        rows.zip(a.par_chunks_mut(w)).enumerate().for_each(|(i, (row, a))| convert(i, row, Some(a)));
    } else {
        rows.enumerate().for_each(|(i, row)| convert(i, row, None));
    }
}

enum Audio {
    Aac(Box<craft_audio::aac::Encoder>),
    #[cfg(not(target_arch = "wasm32"))]
    Pending,
    Pcm,
}

/// Keep both frame and audio boundaries integral when their common clock fits.
/// With an exotic frame rate, prioritize exact audio edits and round video once.
fn movie_clock(rate: FrameRate, audio_rate: Option<u32>) -> Result<u32> {
    if !(1..=i64::from(u32::MAX)).contains(&rate.num) || !(1..=i64::from(u32::MAX)).contains(&rate.den) {
        return Err(ExportError::Unsupported("Movie frame rate exceeds the container clock range".into()));
    }
    let Some(sr) = audio_rate else { return Ok(rate.num as u32) };
    let ratio = FrameRate::new(rate.num, i64::from(sr));
    Ok(sr.checked_mul(ratio.num as u32).unwrap_or(sr))
}

/// Open before any video submission. AAC gets float samples independent of the saved
/// PCM preference. Its AudioSpecificConfig is authoritative even above 65535 Hz,
/// where the legacy 16.16 sample entry field cannot represent the sampling rate.
fn prepare_audio(brand: Brand, output: &OutputModule, samples: u64, movie_ts: u32) -> Result<(Audio, TrackConfig)> {
    let sr = output.audio_sample_rate;
    let chans = u32::from(output.audio_channels);
    if !(1..=2).contains(&chans) {
        return Err(ExportError::Unsupported(format!("Movie audio requires mono or stereo, got {chans} channels")));
    }
    if brand == Brand::Mov {
        let (bits, float) = match output.audio_format {
            AudioFormat::S16 => (16, false),
            AudioFormat::S24 => (24, false),
            AudioFormat::F32 => (32, true),
        };
        let pcm = PcmConfig { bits, float, big_endian: false, signed: true, channels: chans, sample_rate: f64::from(sr) };
        return Ok((Audio::Pcm, TrackConfig::new(SampleEntry::pcm(pcm), sr)));
    }
    let kbps = output.aac_target_kbps();
    let config = craft_audio::aac::EncoderConfig::cbr(sr, chans as usize, kbps * 1000);
    let encoder =
        craft_audio::aac::Encoder::new(config).map_err(|e| ExportError::Unsupported(format!("AAC at {sr} Hz, {chans} channels and {kbps} kbps: {e}")))?;
    let entry = SampleEntry::aac(encoder.audio_specific_config(), chans, sr);
    if !matches!(&entry.codec, CodecConfig::Aac(c) if c.object_type == 2 && c.sample_rate == sr && c.channels() == chans) {
        return Err(enc("AAC-LC decoder configuration disagrees with the requested audio track"));
    }
    // Keep complete access units. The edit removes both priming and tail padding.
    // Declare the one preceding access unit required to prime an AAC-LC decoder.
    let mut track = TrackConfig::new(entry, sr);
    if movie_ts == 0 || !movie_ts.is_multiple_of(sr) {
        return Err(enc("Movie clock cannot represent the AAC edit exactly"));
    }
    let segment_duration = samples.checked_mul(u64::from(movie_ts / sr)).ok_or_else(|| enc("AAC edit duration overflow"))?;
    track.edits = vec![craft_media::isobmff::Edit { segment_duration, media_time: i64::from(encoder.priming_samples()), media_rate: 0x10000 }];
    track.roll_distance = Some(-1);
    Ok((Audio::Aac(Box::new(encoder)), track))
}

const AAC_FRAME: u32 = craft_audio::aac::FRAME_LEN as u32;

/// One encoded sample of a movie's audio track: its bytes and its duration in audio samples.
type AudioSample = (Vec<u8>, u32);

/// One packet budget for the entire 48 kHz track, including priming once.
/// Check the actual mux submissions independently of encoder statistics.
struct AacPlan {
    samples: u64,
    remaining: u64,
}

impl AacPlan {
    fn new(track: &TrackConfig, movie_ts: u32, priming: i64) -> Result<Self> {
        let [edit] = track.edits.as_slice() else { return Err(enc("Expected one AAC edit")) };
        let scale = u64::from(movie_ts / 48_000);
        if scale == 0
            || !movie_ts.is_multiple_of(48_000)
            || !edit.segment_duration.is_multiple_of(scale)
            || edit.media_time != priming
            || edit.media_rate != 0x10000
        {
            return Err(enc("Invalid 48 kHz AAC edit or priming"));
        }
        let samples = edit.segment_duration / scale;
        let media = samples.checked_add_signed(priming).ok_or_else(|| enc("AAC media duration overflow"))?;
        Ok(Self { samples, remaining: media.div_ceil(u64::from(AAC_FRAME)) })
    }

    fn submit(&mut self, packets: &[AudioSample]) -> Result<()> {
        if packets.iter().any(|(data, duration)| data.is_empty() || *duration != AAC_FRAME) {
            return Err(enc("Invalid AAC access unit"));
        }
        self.remaining = self.remaining.checked_sub(packets.len() as u64).ok_or_else(|| enc("Extra AAC access units"))?;
        Ok(())
    }

    fn finish(self, samples: u64) -> Result<()> {
        if self.samples != samples {
            return Err(enc("AAC edit length disagrees with the selected span"));
        }
        if self.remaining != 0 {
            return Err(enc("Missing AAC access units"));
        }
        Ok(())
    }
}

/// One audio step of a movie: mixing and encoding count as audio, muxing the encoded samples as
/// writing, so a slow destination shows up as writing. Each part keeps its time on an error.
fn audio_step<W: Write + std::io::Seek>(
    job: &Cx,
    mux: &mut Mp4Writer<W>,
    track: usize,
    plan: Option<&mut AacPlan>,
    encode: impl FnOnce() -> Result<Vec<AudioSample>>,
) -> Result<()> {
    let samples = job.timed(Stage::Audio, encode)?;
    write_audio(job, mux, track, plan, &samples)
}

fn write_audio<W: Write + std::io::Seek>(job: &Cx, mux: &mut Mp4Writer<W>, track: usize, plan: Option<&mut AacPlan>, samples: &[AudioSample]) -> Result<()> {
    if let Some(plan) = plan {
        plan.submit(samples)?;
    }
    job.timed(Stage::Write, || -> Result<()> {
        for (data, duration) in samples {
            mux.write_sample(track, WriteSample { data, duration: *duration, composition_offset: 0, is_sync: true }).map_err(mux_err)?;
        }
        Ok(())
    })
}

fn deinterleave(buf: &[f32], channels: usize) -> Vec<Vec<f32>> {
    (0..channels).map(|c| buf.chunks_exact(channels).map(|p| p[c]).collect()).collect()
}

/// The comp's audio over `n` samples from `start`, interleaved with the module's channel count
/// (mono = the average of left and right).
pub(crate) fn mix(cx: &Cx, start: effectcraft_time::Tick, n: usize, sr: u32) -> Vec<f32> {
    mix_channels(cx, start, n, sr, cx.output.audio_channels)
}

pub(crate) fn mix_channels(cx: &Cx, start: Tick, n: usize, sr: u32, channels: u8) -> Vec<f32> {
    let st = effectcraft_render::audio::mix_comp(&cx.project, cx.footage, cx.expr, cx.comp, start, n, sr);
    if channels == 1 { mono(&st).collect() } else { st }
}

pub(crate) fn mono(stereo: &[f32]) -> impl Iterator<Item = f32> {
    stereo.as_chunks::<2>().0.iter().map(|p| (p[0] + p[1]) * 0.5)
}

/// PCM bytes of samples in `fmt` (little or big endian).
pub(crate) fn pcm_bytes(buf: &[f32], fmt: AudioFormat, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for &s in buf {
        let s = s.clamp(-1.0, 1.0);
        match fmt {
            AudioFormat::S16 => {
                let v = (s * 32767.0).round() as i16;
                out.extend_from_slice(&if big_endian { v.to_be_bytes() } else { v.to_le_bytes() });
            }
            AudioFormat::S24 => {
                let v = (s * 8_388_607.0).round() as i32;
                let b = v.to_le_bytes();
                if big_endian {
                    out.extend_from_slice(&[b[2], b[1], b[0]]);
                } else {
                    out.extend_from_slice(&b[..3]);
                }
            }
            AudioFormat::F32 => out.extend_from_slice(&if big_endian { s.to_be_bytes() } else { s.to_le_bytes() }),
        }
    }
    out
}

// the movie

type Writer<'f, 's> = fragment::Mux<'f, &'f mut Broadcast<Out<'s>, Mp4Mirror>>;

// Keep render batches and PCM interleaving unchanged. Estimate up to four concurrent
// encodes within 192 MiB, falling back to serial for an oversized frame.
fn mov_workers(w: u32, h: u32, prores: Option<ProResProfile>, alpha: bool) -> usize {
    (192 * 1024 * 1024 / mov_worker_bytes(w, h, prores, alpha).max(1)).clamp(1, 4) as usize
}

fn mov_worker_bytes(w: u32, h: u32, prores: Option<ProResProfile>, alpha: bool) -> u64 {
    let (w, h) = (u64::from(w), u64::from(h));
    if let Some(profile) = prores {
        // RGBA promotes 4:2:2 to 4:4:4:4 in ProRes::new. Even for 4:2:2, craft-video
        // reserves three full f32 coefficient planes over padded 16x16 macroblocks.
        let planes = if alpha {
            8
        } else if profile.is_4444() {
            6
        } else {
            4
        };
        // Allow 2 B/px for colour in both slices and the assembled packet. Alpha
        // also has a separate prepared copy at roughly 2 B/px.
        let packets = 2 * 2 + if alpha { 3 * 2 } else { 0 };
        let blocks = w.div_ceil(16) * h.div_ceil(16);
        blocks.saturating_mul(256 * (planes + 12 + packets))
    } else {
        // Raw RGB or ARGB packet, with even row stride.
        (w * if alpha { 4 } else { 3 }).next_multiple_of(2).saturating_mul(h)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum EncoderWork {
    PrivatePool,
    MovWindow,
    ClosedGroups,
    // The open helper already owns the hardware reservation.
    Hardware,
}

#[cfg(not(target_arch = "wasm32"))]
impl EncoderWork {
    fn demand(self, render: usize, width: usize, bytes: usize) -> (usize, usize) {
        match self {
            // The submitting worker can be occupied alongside the private pool.
            Self::PrivatePool => (render + 1 + if width > 1 { width } else { 0 }, bytes),
            // Rayon includes the submitting worker in the window.
            Self::MovWindow => (render + width, bytes.saturating_mul(width)),
            // Parallel GOP passes render then encode. A shorter fresh run can
            // instead use a single encoder beside the next render.
            Self::ClosedGroups => (width.max(render + 1), bytes.saturating_mul(width)),
            Self::Hardware => (render, 0),
        }
    }

    /// Try smaller complete vectors. Never acquire a child grant while
    /// holding a parent grant. A declined job still has its calling thread.
    fn admit<G>(self, render: usize, requested: usize, bytes: usize, mut acquire: impl FnMut(usize, usize) -> Option<G>) -> (usize, bool, Option<G>) {
        let mut overlap = render;
        loop {
            let mut width = requested;
            loop {
                let (workers, ram) = self.demand(overlap, width, bytes);
                if workers == 0 {
                    return (1, false, None);
                }
                if let Some(grant) = acquire(workers, ram) {
                    return (width, overlap > 0, Some(grant));
                }
                if width == 1 {
                    break;
                }
                // Gops::new chooses its own lane count. Either cover the
                // whole run or build one serial encoder before any input.
                width = if matches!(self, Self::ClosedGroups) { 1 } else { width / 2 };
            }
            if overlap == 0 {
                return (1, false, None);
            }
            overlap = 0;
        }
    }
}

struct MovieWorkers {
    overlap: bool,
    mov: usize,
    h264: Option<usize>,
    gop_pool: usize,
    #[cfg(not(target_arch = "wasm32"))]
    grant: Option<crate::resources::Grant>,
}

#[cfg(not(target_arch = "wasm32"))]
impl MovieWorkers {
    fn admit(&mut self, job: &Cx, (w, h): (u32, u32), total: u64, keyint: u32, external: bool, beside: &Beside) {
        use effectcraft_project::render_queue::RateControlMode;

        let render = beside.render_pool().map_or(0, rayon::ThreadPool::current_num_threads);
        let format = job.output.format;
        // As in gop::lane_limit, allow for padding, references and search scratch.
        let picture = (w.max(128) as usize).saturating_mul(h.max(128) as usize).saturating_mul(40);
        let (work, requested, bytes) = if external {
            (EncoderWork::Hardware, 1, 0)
        } else if format == OutputFormat::H264 {
            let cores = std::thread::available_parallelism().map_or(1, usize::from);
            let width = self.h264.unwrap_or(cores).min(h.div_ceil(64) as usize).max(1);
            let private = (EncoderWork::PrivatePool, width, picture);
            if job.even_groups && even::takes(job.output, keyint) && !job.deferred() && crate::gop::free_for_lanes(job).is_some() {
                let groups = job.cut_groups.as_ref().map_or_else(|| total.div_ceil(u64::from(keyint)), |cuts| cuts.groups() as u64);
                let (lanes, bytes) = crate::gop::lane_limit(job, w, h, groups, rayon::current_num_threads());
                if lanes > 1 { (EncoderWork::ClosedGroups, lanes, bytes) } else { private }
            } else {
                private
            }
        } else if matches!(format, OutputFormat::ProRes | OutputFormat::Uncompressed) {
            let prores = (format == OutputFormat::ProRes).then_some(job.output.effective_prores_profile());
            let bytes = mov_worker_bytes(w, h, prores, job.output.channels == Channels::Rgba);
            (EncoderWork::MovWindow, self.mov, usize::try_from(bytes).unwrap_or(usize::MAX))
        } else {
            // Bound every fresh run, including restarts after replay. Don't
            // assume a transient per-job frame cap will still apply later.
            let independent = (job.even_groups && format == OutputFormat::Av1) || job.output.codec.rate_control == RateControlMode::Quality;
            let groups = if keyint > 0 && independent && !job.deferred() { total.div_ceil(u64::from(keyint)) } else { 1 };
            let (width, bytes) = crate::gop::lane_limit(job, w, h, groups, rayon::current_num_threads());
            (EncoderWork::ClosedGroups, width, bytes)
        };
        let (width, overlap, grant) = work.admit(render, requested, bytes, |workers, ram| crate::resources::try_acquire(workers, ram, 0));
        self.overlap = overlap;
        self.mov = self.mov.min(width);
        // A short replay tail can take the serial path under a group
        // reservation. Don't multiply the grant with a private slice pool.
        self.h264 = Some(if matches!(work, EncoderWork::ClosedGroups) { 1 } else { width });
        self.gop_pool = if width > 1 && matches!(work, EncoderWork::ClosedGroups) { rayon::current_num_threads() } else { 0 };
        self.grant = grant;
        let held = self.grant.as_ref().map(|g| g.reserved());
        log::debug!(target: "effectcraft_export", "{work:?}: width limit {width}/{requested}, overlap {overlap}, reservation {held:?}");
    }
}

// The cap on a batch's encode windows, which run beside the next batch's render. A render batch
// holds up to `batch` frames and a parallel window up to `workers` more, so windows stay whole
// (`None`) only with no CPU cap or one that holds both. Under a smaller cap one frame at a time
// encodes, so the encode still overlaps the render.
fn window_cap(workers: usize, batch: usize, cpu_cap: Option<usize>) -> Option<usize> {
    cpu_cap.filter(|&n| n < batch.saturating_add(workers)).map(|_| 1)
}

// Indexed collect preserves frame order, including which error the writer encounters first.
fn encode_window<T: Send>(
    encoders: &mut [Box<dyn VideoEncoder + '_>],
    frames: &mut [T],
    submit: impl Fn(&mut dyn VideoEncoder, &mut T, usize) -> Result<Vec<Packet>> + Sync,
) -> Vec<Result<Vec<Packet>>> {
    debug_assert!(frames.len() <= encoders.len());
    encoders.par_iter_mut().zip(frames).enumerate().map(|(k, (v, px))| submit(v.as_mut(), px, k)).collect()
}

// Packets reach `emit` in frame order. A window holds at most one frame per encoder and no more
// than `cap` (CPU frames in flight, #1615), so at most that many are encoded at once.
fn encode_batch<T: Send>(
    encoders: &mut [Box<dyn VideoEncoder + '_>],
    frames: &mut [T],
    submit: impl Fn(&mut dyn VideoEncoder, &mut T, usize) -> Result<Vec<Packet>> + Sync,
    cap: Option<usize>,
    encoded: impl Fn(Instant),
    mut emit: impl FnMut(&T, Vec<Packet>) -> Result<()>,
) -> Result<()> {
    let len = cap.unwrap_or(usize::MAX).min(encoders.len()).max(1);
    for (i, window) in frames.chunks_mut(len).enumerate() {
        let offset = i * len;
        let t = Instant::now();
        if let [px] = window {
            // Stateful MP4 encoders always use this serial path.
            let packets = submit(encoders[0].as_mut(), px, offset);
            encoded(t);
            emit(px, packets?)?;
        } else {
            let results = encode_window(encoders, window, |v, px, k| submit(v, px, offset + k));
            encoded(t);
            for (px, packets) in window.iter().zip(results) {
                emit(px, packets?)?;
            }
        }
    }
    Ok(())
}

/// Distinct output ticks can sample the same source picture. Compare the final, packed
/// inputs within a batch, without retaining any of the borrowed bytes.
#[derive(Default)]
pub(crate) struct PackedComparison {
    skip: u8,
}

impl PackedComparison {
    /// Compare only owned final surfaces with identical packing. A mapped
    /// lease can be reused by allocation identity but is never read here.
    pub(crate) fn equal_surface(&mut self, a: &Pixels, b: &Pixels) -> bool {
        let Some((a, b)) = self.surface_candidate(a, b) else { return false };
        if a == b {
            return true;
        }
        self.decline_dense();
        false
    }

    /// A cheap rejection filter only. The consumer must still compare
    /// every byte, either for equality or to construct exact patch spans.
    pub(crate) fn surface_candidate<'a>(&mut self, a: &'a Pixels, b: &'a Pixels) -> Option<(&'a [u8], &'a [u8])> {
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        let (a, b) = match (a, b) {
            (Pixels::ByteSurface(x, a), Pixels::ByteSurface(y, b)) if x == y => (a, b),
            (Pixels::Surface(x, a), Pixels::Surface(y, b)) if x == y => (a, b),
            _ => return None,
        };
        probes_match(a, b, 64).then_some((a.as_slice(), b.as_slice()))
    }

    pub(crate) fn decline_dense(&mut self) {
        self.skip = 7;
    }

    pub(crate) fn equal_planes(&mut self, a: &Frame420, b: &Frame420) -> bool {
        fn plausible<T: PartialEq>(a: &Planes<T>, b: &Planes<T>, block: usize) -> bool {
            probes_match(&a.y, &b.y, block) && probes_match(&a.u, &b.u, block) && probes_match(&a.v, &b.v, block)
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        let candidate = match (a, b) {
            (Frame420::Bits8(a), Frame420::Bits8(b)) => plausible(a, b, 64),
            (Frame420::Bits10(a), Frame420::Bits10(b)) => plausible(a, b, 32),
            _ => false,
        };
        if !candidate {
            return false;
        }
        if a == b {
            return true;
        }
        self.decline_dense();
        false
    }
}

/// Cheap rejection only. Matching probes never authorize packet reuse.
fn probes_match<T: PartialEq>(a: &[T], b: &[T], block: usize) -> bool {
    let n = a.len();
    n == b.len() && (n < 8 * block || [0, n / 4, n / 2, n - n / 4, n - block].into_iter().all(|i| a[i..i + block] == b[i..i + block]))
}

/// Distinct output ticks can produce the same final codec input, even when
/// render keys or pre-quantization float pixels differ. Borrow existing planes.
#[derive(Default)]
struct ProResComparison {
    deep: bool,
    skip: u8,
}

impl ProResComparison {
    fn equal(&mut self, a: &Pixels, b: &Pixels) -> bool {
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        let same = match (self.deep, a, b) {
            (false, Pixels::Rgba(a), Pixels::Rgba(b)) if probes_match(a, b, 64) => a == b,
            (true, Pixels::ProRes(Ok(a)), Pixels::ProRes(Ok(b))) => {
                // Probe *all* planes before scanning any complete plane. A
                // moving matte can change alpha alone over static colour.
                if !probes_match(&a.y, &b.y, 32)
                    || !probes_match(&a.cb, &b.cb, 32)
                    || !probes_match(&a.cr, &b.cr, 32)
                    || !probes_match(a.alpha.as_deref().unwrap_or_default(), b.alpha.as_deref().unwrap_or_default(), 32)
                {
                    return false;
                }
                // Frame equality covers layout, metadata, all nominal bits
                // and the distinction between missing and present alpha.
                a == b
            }
            _ => return false,
        };
        if same {
            return true;
        }
        // With persistent small changes, spend at most one full miss per eight pairs.
        self.skip = 7;
        false
    }
}

/// Only the actual last allocation can continue by pointer into the next batch.
/// A run of equal pictures can contain several different allocations.
fn continuing_picture(run: &[Arc<Pixels>], batch_refs: usize) -> Option<Arc<Pixels>> {
    let last = run.last()?;
    (Arc::strong_count(last) > batch_refs).then(|| Arc::clone(last))
}

/// Only fresh encoder output can extend retained streams and period captures.
/// A ready sample already carries its own duration (replay or a raw MOV hold).
enum Video<'a> {
    Encoded(&'a [Packet], u64),
    Ready(WriteSample<'a>),
}

/// The first batch waits for track setup. Keep a held MOV sample once even
/// there, then borrow it once per display tick when the writer is ready.
enum PacketRun {
    Once(Vec<Packet>),
    Held(Arc<Packet>, usize),
}

impl PacketRun {
    fn packets(&self) -> &[Packet] {
        match self {
            Self::Once(ps) => ps,
            Self::Held(packet, _) => std::slice::from_ref(packet.as_ref()),
        }
    }

    fn samples(&self) -> impl Iterator<Item = &[Packet]> {
        let count = match self {
            Self::Once(_) => 1,
            Self::Held(_, count) => *count,
        };
        std::iter::repeat_n(self.packets(), count)
    }

    // Preserve the original single write and capture for a delayed MP4
    // encoder. Its packets need not correspond one-to-one to input frames.
    fn stage(self, pending: &mut Vec<Self>) {
        match (pending.last_mut(), self) {
            (Some(Self::Once(previous)), Self::Once(ps)) => previous.extend(ps),
            (_, run) => pending.push(run),
        }
    }

    fn into_last(self) -> Option<Packet> {
        match self {
            Self::Once(mut ps) => ps.pop(),
            Self::Held(packet, _) => Arc::into_inner(packet),
        }
    }
}

/// Encodes a picture that several frames share ([`Cx::shared`]) once, in a codec whose samples
/// stand alone; elsewhere every frame passes through the encoder.
struct Repeats<'a> {
    producer: Option<&'a priors::Producer<'a>>,
    #[cfg(not(target_arch = "wasm32"))]
    raw_cycle: Option<&'a crate::frontier::Cycle>,
    independent: bool,
    compare: Option<ProResComparison>,
    /// The last batch's last picture with its sample, for a hold that goes on.
    last: Option<(Arc<Pixels>, Arc<Packet>)>,
}

impl Repeats<'_> {
    fn new(format: OutputFormat, depth: BitDepth, strict: bool, threads: usize) -> Self {
        // Only 8-bit serial jobs have a separate RGBA reuse slot.
        let deep = depth != BitDepth::Bpc8;
        let compare = strict && !cfg!(target_arch = "wasm32") && format == OutputFormat::ProRes && (deep || threads > 1);
        Self {
            producer: None,
            #[cfg(not(target_arch = "wasm32"))]
            raw_cycle: None,
            independent: matches!(format, OutputFormat::ProRes | OutputFormat::Uncompressed),
            compare: compare.then_some(ProResComparison { deep, skip: 0 }),
            last: None,
        }
    }

    /// Hand the last picture to serial RGBA reuse instead of carrying two
    /// copies of it. Release the batch and our packet reference before
    /// trying to take ownership. A renderer may still hold its own input.
    fn serial_seed(&mut self, mut frames: Vec<Arc<Pixels>>, pending: &[PacketRun]) -> Option<Vec<u8>> {
        let last = frames.pop()?;
        let Pixels::Rgba(bytes) = last.as_ref() else { return None };
        let encoded = pending.last()?.packets().last()?.data.capacity();
        if !Reuse::<Packet>::fits(bytes.len(), encoded) {
            return None;
        }
        drop(frames);
        self.last = None;
        let rgba = last.into_rgba()?;
        Reuse::<Packet>::fits(rgba.capacity(), encoded).then_some(rgba)
    }

    /// [`encode_batch`] over `frames`.
    fn encode(
        &mut self,
        encoders: &mut [Box<dyn VideoEncoder + '_>],
        frames: &mut [Arc<Pixels>],
        start: u64,
        cap: Option<usize>,
        encoded: impl Fn(Instant),
        mut emit: impl FnMut(PacketRun) -> Result<()>,
    ) -> Result<()> {
        let producer = self.producer;
        if !self.independent {
            return encode_batch(
                encoders,
                frames,
                |v, px, k| priors::submit_shared(producer, v, px, start + k as u64),
                cap,
                encoded,
                |_, ps| emit(PacketRun::Once(ps)),
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slots) = self.raw_cycle.and_then(|cycle| cycle.raw_slots(start, frames)) {
            return encode_raw_cycle(encoders, frames, start, &slots, cap, encoded, emit);
        }
        let mut next = start;
        // A render window can end inside a hold even when the next renderer
        // returns a fresh allocation. Check the seam before the interior so
        // the full-comparison backoff sees changes in display order.
        let mut equal = |a: &Arc<Pixels>, b: &Arc<Pixels>| {
            Arc::ptr_eq(a, b)
                || self.compare.as_mut().is_some_and(|c| {
                    // Charge full-plane reads even when this batch never enters
                    // encode_batch. Emitting the held packet is timed separately.
                    let started = Instant::now();
                    let same = c.equal(a, b);
                    encoded(started);
                    same
                })
        };
        let carry = self.last.take().and_then(|(picture, packet)| equal(&picture, frames.first()?).then_some(packet));
        // Count before splitting. Check external ownership only at emission
        // so render-ahead can release the tail while encoding runs.
        let batch_refs = frames.last().map_or(0, |last| frames.iter().filter(|p| Arc::ptr_eq(p, last)).count());
        let mut runs = frames.chunk_by_mut(equal).peekable();
        if let Some(packet) = carry
            && let Some(run) = runs.next()
        {
            emit(PacketRun::Held(Arc::clone(&packet), run.len()))?;
            next += run.len() as u64;
            if runs.peek().is_none() {
                self.last = continuing_picture(run, batch_refs).map(|p| (p, packet));
                return Ok(());
            }
        }
        // A collapsed run still starts at its real display index, even after a carried hold.
        let mut runs: Vec<_> = runs
            .map(|run| {
                let index = next;
                next += run.len() as u64;
                (index, run)
            })
            .collect();
        let mut remaining = runs.len();
        encode_batch(
            encoders,
            &mut runs,
            |v, (index, run), _| {
                if let Some(packet) = v.take_sample(&mut run[0]) {
                    return Ok(vec![packet]);
                }
                priors::submit(producer, v, &run[0], *index)
            },
            cap,
            encoded,
            |(_, run), mut packets| {
                remaining -= 1;
                if !independent_sample(&packets) {
                    if run.len() > 1 {
                        return Err(enc("cannot repeat a dependent movie sample"));
                    }
                    return emit(PacketRun::Once(packets));
                }
                let carry = if remaining == 0 { continuing_picture(run, batch_refs) } else { None };
                if run.len() == 1 && carry.is_none() {
                    return emit(PacketRun::Once(packets));
                }
                let packet = Arc::new(packets.pop().ok_or_else(|| enc("missing independent movie sample"))?);
                self.last = carry.map(|picture| (picture, Arc::clone(&packet)));
                emit(PacketRun::Held(packet, run.len()))
            },
        )
    }
}

/// Only the built-in uncompressed MOV encoder is stateless and produces
/// exactly one fixed-stride RGB packet per input here. Keep the parallel
/// window for new poses, then submit the original display order to the mux.
#[cfg(not(target_arch = "wasm32"))]
fn encode_raw_cycle(
    encoders: &mut [Box<dyn VideoEncoder + '_>],
    frames: &[Arc<Pixels>],
    start: u64,
    slots: &[&std::sync::OnceLock<Arc<Packet>>],
    cap: Option<usize>,
    encoded: impl Fn(Instant),
    mut emit: impl FnMut(PacketRun) -> Result<()>,
) -> Result<()> {
    let mut missing: Vec<usize> = Vec::new();
    for (i, &slot) in slots.iter().enumerate() {
        if slot.get().is_none() && !missing.iter().any(|&j| std::ptr::eq(slots[j], slot)) {
            missing.push(i);
        }
    }
    encode_batch(
        encoders,
        &mut missing,
        |v, &mut i, _| v.encode(&frames[i], start + i as u64),
        cap,
        encoded,
        |&i, mut packets| {
            if !independent_sample(&packets) {
                return Err(enc("cannot repeat a dependent movie sample"));
            }
            let packet = packets.pop().ok_or_else(|| enc("missing raw movie packet"))?;
            if !matches!(&*frames[i], Pixels::Rgba(bytes) if packet.data.capacity() <= bytes.len()) {
                return Err(enc("raw movie packet exceeds reserved input stride"));
            }
            let _ = slots[i].set(Arc::new(packet));
            Ok(())
        },
    )?;
    for slot in slots {
        let packet = slot.get().ok_or_else(|| enc("missing raw movie sample"))?;
        emit(PacketRun::Held(Arc::clone(packet), 1))?;
    }
    Ok(())
}

/// Track descriptions and edit lists for the full movie, independent of
/// which stretches we encode and which were already on disk.
struct MovieTracks {
    brand: Brand,
    w: u32,
    h: u32,
    total: u64,
    rate: FrameRate,
    movie_ts: u32,
    audio: Option<(Audio, TrackConfig)>,
}

fn encode_aac(encoder: &mut craft_audio::aac::Encoder, pcm: &[f32], channels: usize) -> Vec<AudioSample> {
    let planar = deinterleave(pcm, channels);
    let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
    encoder.encode(&refs).into_iter().map(|au| (au, AAC_FRAME)).collect()
}

#[cfg(feature = "pcm-cache")]
mod pcm_receipt;

struct MovieAudio {
    plan: Option<AacPlan>,
    #[cfg(feature = "pcm-cache")]
    receipt: Option<pcm_receipt::Receipt>,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<aac_worker::Worker>,
    track: Option<(Audio, usize)>,
    sr: u32,
    chans: u32,
    afmt: AudioFormat,
}

impl MovieTracks {
    fn add(self, job: &Cx, comp: &Comp, mut entry: SampleEntry, media_start: Option<i64>, mux: &mut Writer) -> Result<(usize, MovieAudio)> {
        let Self { brand, w, h, total, rate, movie_ts, audio } = self;
        if brand == Brand::Mov && job.settings.field_render != FieldRender::Off {
            let (fw, fh) = job.settings.output_size(comp);
            let (top, left, bottom, right) = job.output.crop.edges(fw, fh, job.settings.effective_scale(comp));
            let cropped_width = (fw as i32 - left - right).max(1) as u32;
            let cropped_height = (fh as i32 - top - bottom).max(1) as u32;
            // Resize works on the woven frame. Changing its height mixes the fields. Low quality
            // also halves both axes as a prefilter at mean scale < 0.5 (sqrt of the scale product),
            // even at unchanged height when the new width is less than a quarter of the old one.
            let mixes_rows = h != cropped_height || (job.output.resize.quality == ResizeQuality::Low && w * 4 < cropped_width);
            if !mixes_rows {
                tag_fields(&mut entry, job.settings.field_render, top);
            }
        }
        let mut vcfg = TrackConfig::new(entry, rate.num as u32);
        if let Some(start) = media_start {
            // An explicit edit: the convenience `media_start` edit would subtract the B-frame delay
            // from the media duration and drop the last frame.
            let frames_ts = u128::from(total) * rate.den as u128;
            let seg = (frames_ts * u128::from(movie_ts) + rate.num as u128 / 2) / rate.num as u128;
            let segment_duration = u64::try_from(seg).map_err(|_| enc("Video edit duration overflow"))?;
            vcfg.edits = vec![craft_media::isobmff::Edit { segment_duration, media_time: start, media_rate: 0x10000 }];
        }
        let vt = job.timed(Stage::Write, || mux.add_track(vcfg).map_err(mux_err))?;
        let plan = if let Some((Audio::Aac(encoder), config)) = &audio
            && job.output.audio_sample_rate == 48_000
            && cfg!(feature = "pcm-cache")
        {
            Some(AacPlan::new(config, movie_ts, i64::from(encoder.priming_samples()))?)
        } else {
            None
        };
        let track = match audio {
            Some((encoder, config)) => Some((encoder, mux.add_track(config).map_err(mux_err)?)),
            None => None,
        };
        #[cfg(not(target_arch = "wasm32"))]
        let worker = if matches!(track, Some((Audio::Aac(_), _)))
            && crate::switch::Exact::ParallelAac.on()
            && std::thread::available_parallelism().is_ok_and(|n| n.get() > 1)
        {
            aac_worker::Worker::start(usize::from(job.output.audio_channels))
        } else {
            None
        };
        Ok((
            vt,
            MovieAudio {
                plan,
                #[cfg(feature = "pcm-cache")]
                receipt: matches!(track, Some((Audio::Aac(_), _)))
                    .then(|| pcm_receipt::Receipt::new(job.settings.span(comp).0.to_units_floor(i64::from(job.output.audio_sample_rate)))),
                #[cfg(not(target_arch = "wasm32"))]
                worker,
                track,
                sr: job.output.audio_sample_rate,
                chans: u32::from(job.output.audio_channels),
                afmt: job.output.audio_format,
            },
        ))
    }
}

impl MovieAudio {
    // Every video path, including replay and delayed packets, crosses this
    // barrier before writing. Waiting for AAC is neither mux nor codec work.
    fn drain(&mut self, _job: &Cx, _mux: &mut Writer) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((audio @ Audio::Pending, track)) = self.track.as_mut() {
            check_movie_stop(_job)?;
            let worker = self.worker.as_ref().ok_or_else(|| enc("Missing pending AAC worker"))?;
            let aac_worker::Done { encoder, packets, elapsed } = worker.receive()?;
            _job.audio_work(elapsed);
            *audio = Audio::Aac(encoder);
            write_audio(_job, _mux.audio()?, *track, self.plan.as_mut(), &packets)?;
        }
        Ok(())
    }

    // Return the worker grant before mux backpatches and caller-owned sink callbacks.
    fn finish(mut self, job: &Cx, mux: &mut Writer, samples: u64) -> Result<()> {
        self.drain(job, mux)?;
        check_movie_stop(job)?;
        // Each write is timed before its error is passed on: a failed export's line keeps the time.
        if let Some((Audio::Aac(e), at)) = self.track.as_mut() {
            audio_step(job, mux.audio()?, *at, self.plan.as_mut(), || {
                let tail = e.flush();
                let expected = (samples + u64::from(e.priming_samples())).div_ceil(u64::from(AAC_FRAME));
                if e.stats().frames != expected {
                    return Err(enc("AAC drain does not cover the selected edit and priming exactly"));
                }
                Ok(tail.into_iter().map(|au| (au, AAC_FRAME)).collect())
            })?;
            #[cfg(feature = "pcm-cache")]
            if let Some(receipt) = self.receipt {
                let (blocks, hits) = receipt.verify(samples).map_err(enc)?;
                log::info!(target: "effectcraft_export",
                    "pcm-cache rate={} channels={} samples={samples} blocks={blocks} child_hits={hits} priming={} aac_frames={}",
                    self.sr, self.chans, e.priming_samples(), e.stats().frames);
            }
        }
        if let Some(plan) = self.plan {
            plan.finish(samples)?;
        }
        Ok(())
    }

    fn until(&mut self, job: &Cx, mux: &mut Writer, until: Tick, cursor: &mut i64) -> Result<()> {
        let (sr, chans, afmt) = (self.sr, self.chans, self.afmt);
        if self.track.is_none() {
            return Ok(());
        }
        let end = until.to_units_floor(i64::from(sr));
        if end <= *cursor {
            return Ok(());
        }
        self.drain(job, mux)?;
        let Some((a, at)) = self.track.as_mut() else { return Ok(()) };
        let n = (end - *cursor) as usize;
        let start = Tick::from_units(*cursor, i64::from(sr));
        let start = if start.to_units_floor(i64::from(sr)) < *cursor { Tick(start.0.saturating_add(1)) } else { start };
        #[cfg(not(feature = "pcm-cache"))]
        let buf = job.timed(Stage::Audio, || mix(job, start, n, sr));
        #[cfg(feature = "pcm-cache")]
        let buf = job.timed(Stage::Audio, || -> Result<_> {
            let Some(receipt) = &mut self.receipt else { return Ok(mix(job, start, n, sr)) };
            let (buf, hits) = if self.plan.is_some()
                && let Some(caches) = job.options.caches
            {
                let (stereo, hits) = effectcraft_render::audio::mix_queue_pcm(&job.project, job.footage, job.expr, caches.cpu, job.comp, start, n);
                (if chans == 1 { mono(&stereo).collect() } else { stereo }, hits)
            } else if job.expr.is_none() {
                let (stereo, hits) = effectcraft_render::audio::mix_comp_cached(&job.project, job.footage, job.comp, start, n, sr);
                (if chans == 1 { mono(&stereo).collect() } else { stereo }, hits)
            } else {
                (mix(job, start, n, sr), 0)
            };
            receipt.record(*cursor, end, chans as usize, buf.len(), hits).map_err(enc)?;
            Ok(buf)
        })?;
        *cursor = end;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = &self.worker
            && std::mem::size_of_val(buf.as_slice()) <= 2 << 20
        {
            let Audio::Aac(encoder) = std::mem::replace(a, Audio::Pending) else {
                return Err(enc("AAC worker requires a ready encoder"));
            };
            return worker.submit(encoder, buf);
        }
        audio_step(job, mux.audio()?, *at, self.plan.as_mut(), || match a {
            Audio::Aac(e) => Ok(encode_aac(e, &buf, chans as usize)),
            Audio::Pcm => Ok(vec![(pcm_bytes(&buf, afmt, false), n as u32)]),
            #[cfg(not(target_arch = "wasm32"))]
            Audio::Pending => Err(enc("AAC submission before preceding packets were written")),
        })
    }
}

/// One serial batch with the previous picture available for comparison.
fn encode_reusing(
    job: &Cx,
    producer: Option<&priors::Producer<'_>>,
    encoder: &mut dyn VideoEncoder,
    reuse: &mut Option<Reuse<Packet>>,
    frames: Vec<Arc<Pixels>>,
    i: u64,
    mut write_video: impl FnMut(&[Packet]) -> Result<()>,
) -> Result<()> {
    for (k, px) in frames.into_iter().enumerate() {
        if let (Some(slot), Pixels::Rgba(rgba)) = (&mut *reuse, &*px)
            && let Some(packet) = job.timed(Stage::Encode, || slot.lookup(rgba))
        {
            write_video(std::slice::from_ref(packet))?;
            slot.hit();
            continue;
        }
        let mut ps = job.timed(Stage::Encode, || priors::submit_shared(producer, encoder, &px, i + k as u64))?;
        write_video(&ps)?;
        if let Some(slot) = &*reuse {
            *reuse = match ps.as_slice() {
                [packet] if independent_sample(&ps) => {
                    let capacity = packet.data.capacity();
                    ps.pop().zip(px.into_rgba()).and_then(|(p, rgba)| slot.replacement(rgba, p, capacity))
                }
                _ => None,
            };
        }
    }
    Ok(())
}

/// Reserve the render window and worker grants before any encoder consumes
/// input. Keep both grants alive through the final drain, including on errors.
struct MovieSetup<'a> {
    tracks: MovieTracks,
    channels: Channels,
    codes: Codes,
    span_end: Tick,
    cursor: i64,
    samples: u64,
    keyint: u32,
    external: Option<crate::hardware::Hardware<'a>>,
    attempt: Option<(Instant, crate::render_queue::EncoderAttempt)>,
    reuse: Option<Reuse<Packet>>,
    even: bool,
    beside: &'static Beside,
    limits: MovieWorkers,
    window: crate::admission::Window<'static>,
}

struct MuxSetup {
    tracks: MovieTracks,
    window: crate::admission::Window<'static>,
    span_end: Tick,
    cursor: i64,
    samples: u64,
}

fn prepare_mux(job: &Cx, comp: &Comp, w: u32, h: u32, total: u64, window: crate::admission::Window<'static>) -> Result<MuxSetup> {
    let rate = job.settings.rate(comp);
    let fmt = job.output.format;
    let brand = if matches!(fmt, OutputFormat::ProRes | OutputFormat::Uncompressed) { Brand::Mov } else { Brand::Mp4 };
    let (span_start, span_end) = job.settings.span(comp);
    let sr = job.output.audio_sample_rate;
    let requested = wants_audio(job);
    if requested && !(8_000..=192_000).contains(&sr) {
        return Err(ExportError::Unsupported(format!("Movie audio sample rate {sr} Hz is outside 8000–192000 Hz")));
    }
    let cursor = span_start.to_units_floor(i64::from(sr));
    let samples = (span_end.to_units_floor(i64::from(sr)) - cursor).max(0) as u64;
    let with_audio = requested && samples > 0;
    let mut window = window;
    let keyint = job.output.keyint(rate.as_f64());
    if with_audio && job.even_groups && even::takes(job.output, keyint) {
        window.align_audio(keyint);
    }
    let movie_ts = movie_clock(rate, with_audio.then_some(sr))?;
    // Silent ProRes has no track edit. Keep the original MOV header clock
    // when it represents the complete duration exactly. Sample timing always
    // uses the native track clock, including for fractional frame rates.
    let movie_ts = if fmt == OutputFormat::ProRes && !with_audio {
        let default = WriterOptions::new(brand).movie_timescale;
        let ticks = u128::from(total) * rate.den as u128 * u128::from(default);
        if ticks.is_multiple_of(rate.num as u128) { default } else { movie_ts }
    } else {
        movie_ts
    };
    let prepared = with_audio.then(|| prepare_audio(brand, job.output, samples, movie_ts)).transpose()?;
    let tracks = MovieTracks { brand, w, h, total, rate, movie_ts, audio: prepared };
    Ok(MuxSetup { tracks, window, span_end, cursor, samples })
}

fn prepare_movie<'a>(job: &Cx<'a>, comp: &Comp, w: u32, h: u32, total: u64, try_external: bool) -> Result<MovieSetup<'a>> {
    let rate = job.settings.rate(comp);
    let fmt = job.output.format;
    let channels = job.output.channels;
    let codes = output_codes(&job.project.settings, channels);

    let window = crate::admission::admit(job, comp, total)?;
    static SERIAL: Beside = Beside::SERIAL;
    let MuxSetup { tracks, window, span_end, cursor, samples } = prepare_mux(job, comp, w, h, total, window)?;
    let brand = tracks.brand;
    let prores = (fmt == OutputFormat::ProRes).then_some(job.output.effective_prores_profile());
    let keyint = job.output.keyint(rate.as_f64());
    let started = (try_external
        && job.options.hardware.is_some()
        && crate::hardware::takes(fmt)
        && std::env::var_os("EFFECTCRAFT_ENCODER_TRACE").is_some_and(|v| v == "1"))
    .then(Instant::now);
    let external = if try_external { crate::hardware::open(job, w, h, rate, codes)? } else { None };
    let attempt = started.map(|start| {
        let open_seconds = start.elapsed().as_secs_f64();
        let evidence = external.as_ref().map_or(crate::render_queue::EncoderEvidence::Declined, crate::hardware::Hardware::evidence);
        (start, crate::render_queue::EncoderAttempt { evidence, open_seconds, discarded_seconds: None })
    });
    let prime = total > 1 && external.as_ref().is_some_and(crate::hardware::Hardware::prefers_early_submit);
    let beside = if (prime || total > window.frames) && !job.deferred() { Beside::shared() } else { &SERIAL };
    // Frame reuse compares each frame with the previous one, so its frames encode one at a time.
    let reuse = if external.is_none() { Reuse::<Packet>::new(job, w, h, total, window.frames) } else { None };
    let mov = if brand == Brand::Mov && reuse.is_none() {
        mov_workers(w, h, prores, channels == Channels::Rgba).min(total.clamp(1, window.frames) as usize)
    } else {
        1
    };
    // Declared before the encoders so drain and early teardown both run
    // inside the reservation. Only the grant survives across callbacks.
    let limits = MovieWorkers {
        overlap: true,
        mov,
        h264: beside.encoder_threads(),
        gop_pool: usize::MAX,
        #[cfg(not(target_arch = "wasm32"))]
        grant: None,
    };
    #[cfg(not(target_arch = "wasm32"))]
    let limits = {
        let mut limits = limits;
        if crate::resources::enabled() {
            limits.admit(job, (w, h), total, keyint, external.is_some(), beside);
        }
        limits
    };
    let beside = if limits.overlap { beside } else { &SERIAL };

    let even = job.even_groups && external.is_none() && even::takes(job.output, keyint);
    if job.even_groups && !even {
        log::info!(target: "effectcraft_export", "Even groups do not apply to this output: its usual rate control is used");
    }

    Ok(MovieSetup { tracks, channels, codes, span_end, cursor, samples, keyint, external, attempt, reuse, even, beside, limits, window })
}

fn check_movie_stop(job: &Cx) -> Result<()> {
    if job.options.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err(ExportError::Cancelled);
    }
    Ok(())
}

struct MovieRuns {
    first_run: Option<u64>,
    fresh_end: u64,
    capture: Option<period_packets::PeriodPackets>,
}

impl MovieRuns {
    /// Source copies bound both prefetch and encoding. When the first
    /// picture is copied, only the opening encoder's configuration is needed.
    fn with_source(mut self, link: Option<&crate::intermediate::avc::Link>) -> Self {
        if let Some(link) = link {
            self.fresh_end = link.first();
            self.first_run = (self.fresh_end > 0).then_some(self.fresh_end);
        }
        self
    }
}

fn movie_stream<'c, 'a>(
    job: &'c Cx<'a>,
    comp: &'c Comp,
    tracks: &MovieTracks,
    keyint: u32,
    even: bool,
    encoder: &dyn VideoEncoder,
) -> (StreamPlan, Option<Stream<'c, 'a>>) {
    let MovieTracks { brand, rate, total, .. } = *tracks;
    // What an earlier export encoded is taken from there. The rest is made in runs, each a stream
    // of its own: a closed group needs nothing before it.
    let plan = if brand == Brand::Mov {
        StreamPlan::independent(total)
    } else if even {
        StreamPlan::even(keyint, total, rate.den, encoder.media_start().unwrap_or(0))
    } else {
        StreamPlan::mp4(job.output, keyint, total)
    };
    // Legacy histories are keyed by interval and cannot describe irregular shots.
    if job.cut_groups.is_some() {
        return (plan, None);
    }
    let stream = Stream::new(job, comp, plan, || format!("{:?}", encoder.sample_entry()));
    (plan, stream)
}

fn movie_runs(job: &Cx, comp: &Comp, tracks: &MovieTracks, keyint: u32, encoder: &dyn VideoEncoder, runs: &mut Runs<'_, '_, '_>) -> Result<MovieRuns> {
    let MovieTracks { w, h, rate, total, .. } = *tracks;
    let fmt = job.output.format;
    check_movie_stop(job)?;
    // A disk replay takes precedence. Mixing the two schedules would shift
    // the absolute fresh packet offsets used by the in-movie dictionary.
    let first = Some(runs.next(0)).filter(|part| !part.replay()).map(|part| part.end);
    // Plan before either the parallel scheduler or serial render window can cross a hit.
    // Keep the boundary even if storage is abandoned before reaching it.
    let mut fresh_end = total;
    let mut capture = None;
    // Native fallback defaults to the generated-solid proof. Explicit
    // replay controls retain their ordinary precedence. This local choice
    // does not opt the job into wider certificate or other codec paths.
    let splice = job.splice_replay
        || (job.fallback_replay_allowed()
            && std::env::var_os("EFFECTCRAFT_SPLICE_REPLAY").is_none()
            && std::env::var_os("EFFECTCRAFT_PERIOD_REPLAY").is_none()
            && std::env::var_os("EFFECTCRAFT_TESSERA").is_none());
    // One independently decodable sample per frame. Never mix this
    // in-job packet index with the persistent history's source records.
    if fmt == OutputFormat::ProRes
        && !cfg!(target_arch = "wasm32")
        && first == Some(total)
        && job.kept.get().is_none()
        && !job.options.staged_timeline
        && job.options.hardware.is_none()
        && !job.output.resize.enabled
        && std::env::var_os("EFFECTCRAFT_PRORES_REPLAY").is_none_or(|v| v != "0")
        && let Some(mut store) = job.timed(Stage::Render, || period_packets::PeriodPackets::new(job, comp, total, 1, true, ReplayCodec::ProRes))
        && let Some(end) = store.next_hit()
    {
        fresh_end = end;
        capture = Some(store);
    }
    if matches!(fmt, OutputFormat::Hevc | OutputFormat::Av1)
        && keyint > 0
        && !cfg!(target_arch = "wasm32")
        && (splice || crate::switch::Exact::PeriodReplay.on())
        && (1..=i64::from(u32::MAX)).contains(&rate.num)
        && (1..=i64::from(u32::MAX)).contains(&rate.den)
        && u16::try_from(w).is_ok()
        && u16::try_from(h).is_ok()
        && (splice || !wants_audio(job))
        && first == Some(total)
        && job.output.channels == Channels::Rgb
        && !job.options.staged_timeline
        && job.sink.is_none()
        && (job.options.kept.is_none() || runs.allows_local_splice())
        && job.allows_builtin_replay(comp)
        && let Some(codec) = encoder.replay_codec(keyint, job.project.settings.bit_depth)
        && let Some(mut store) = job.timed(Stage::Render, || period_packets::PeriodPackets::new(job, comp, total, keyint, splice, codec))
        && let Some(end) = store.next_hit()
    {
        fresh_end = end;
        capture = Some(store);
    }
    check_movie_stop(job)?;
    Ok(MovieRuns { first_run: first.map(|end| end.min(fresh_end)), fresh_end, capture })
}

fn replay_groups(
    job: &Cx,
    at: &mut u64,
    total: u64,
    capture: &mut Option<period_packets::PeriodPackets>,
    stream: Option<&Stream<'_, '_>>,
    mut emit: impl FnMut(&Packet, u64) -> Result<()>,
) -> Result<u64> {
    let Some(mut store) = capture.take() else { return Ok(total) };
    // No draw means no new source-file record. Seal the fresh group and
    // resume at the actual timeline index, even after a storage refusal.
    if let Some(stream) = stream {
        stream.finish();
    }
    let mut end = total;
    loop {
        if !job.sound() || job.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu) {
            if store.has_pending() {
                let _ = job.replay_miss.set(crate::render_queue::ReplayMiss::RenderState);
            }
            break;
        }
        let Some(next) = store.next_hit() else { break };
        if next > *at {
            // Keep the dictionary across fresh groups, e.g. C in A B A C A.
            *capture = Some(store);
            end = next;
            break;
        }
        let Some(packets) = store.take_group(*at) else {
            let _ = job.replay_miss.set(crate::render_queue::ReplayMiss::GroupUnavailable);
            break;
        };
        let start = *at;
        for packet in packets {
            check_movie_stop(job)?;
            emit(packet, *at + 1)?;
            *at += 1;
        }
        log::debug!(target: "effectcraft_export", "Replayed {:?} samples {start}..{} from this export", job.output.format, *at);
    }
    if let Some(stream) = stream {
        stream.begin(*at);
    }
    Ok(end)
}

type MovieOpening<'a> = crate::gop::Opening<Box<dyn VideoEncoder + 'a>>;
type MovieGops<'a> = crate::gop::Gops<Box<dyn VideoEncoder + 'a>, Vec<Packet>>;

/// Fixed across fresh runs, including restarts on the far side of a cached group.
/// Keep the original thread limits even if the caller resumes on a different pool.
struct MovieEncoders {
    w: u32,
    h: u32,
    rate: FrameRate,
    codes: Codes,
    channels: Channels,
    keyint: u32,
    even: bool,
    threads: Option<usize>,
    gop_pool: usize,
}

impl MovieEncoders {
    // Check on each batch because the render backend can change after admission.
    // The handoff needs a dedicated encoder pool and cannot retain input read logs.
    fn streaming(&self, job: &Cx, comp: &Comp, beside: &Beside, input: Input, brand: Brand, frames: u64) -> Option<Input> {
        (matches!(input.planar(), Input::Yuv420(_) | Input::Main10 { .. })
            && brand == Brand::Mp4
            && self.channels == Channels::Rgb
            && job.options.kept.is_none()
            && frames > 1
            && job.stream_planes(beside, comp, (self.w, self.h), input))
        .then_some(input)
    }

    fn make<'a>(&self, job: &Cx<'a>, end: u64, parallel: bool) -> Result<Box<dyn VideoEncoder + 'a>> {
        let Self { w, h, rate, codes, channels, keyint, even, threads, .. } = *self;
        let om = job.job.output;
        let preset = job.h264_preset();
        let h264 = move || {
            // Parallel groups run on Rayon. Keep the same slice boundaries
            // with just one private codec worker per active group.
            let threads = if parallel { Some(1) } else { threads };
            let mut cfg = h264_config(w, h, rate, om, codes, threads, preset);
            // Each independent group needs one IDR. A second IDR at a
            // cut could meet the next group's under the same id.
            if even {
                cfg.scenecut = false;
            }
            H264::open(cfg, rate, codes)
        };
        let fmt = om.format;
        if even {
            let make: even::Make<'_> = Box::new(move || -> Result<Box<dyn VideoEncoder + '_>> {
                Ok(match fmt {
                    OutputFormat::H264 => Box::new(h264()?),
                    _ => Box::new(crate::hevc_av1::Av1::new(w, h, rate, om, codes)?),
                })
            });
            return Ok(Box::new(even::EvenGroups::new(make, keyint, end, job.cut_groups.clone())?));
        }
        Ok(match fmt {
            OutputFormat::H264 => Box::new(h264()?),
            OutputFormat::Hevc => Box::new(crate::hevc_av1::Hevc::for_job(job, w, h, rate, codes, end)?),
            OutputFormat::Av1 => Box::new(crate::hevc_av1::Av1::for_job(job, w, h, rate, codes)?),
            OutputFormat::Uncompressed => Box::new(crate::uncompressed::Raw::new(w, h, channels == Channels::Rgba)?),
            _ => Box::new(ProRes::new(w, h, om.effective_prores_profile(), channels, prores_colr(codes))),
        })
    }

    fn opening<'a>(&self, job: &Cx<'a>, frames: std::ops::Range<u64>, first: Option<Box<dyn VideoEncoder + 'a>>) -> Result<MovieOpening<'a>> {
        let end = frames.end;
        let make = |parallel| first.map_or_else(|| self.make(job, end, parallel), Ok);
        if self.gop_pool == usize::MAX || (self.gop_pool > 0 && rayon::current_num_threads() <= self.gop_pool) {
            let independent_avc = !cfg!(target_arch = "wasm32") && self.even && job.output.format == OutputFormat::H264;
            crate::gop::Opening::movie(job, self.keyint, (self.w, self.h), frames, independent_avc, make)
        } else {
            Ok(crate::gop::Opening::serial(vec![make(false)?]))
        }
    }

    fn groups<'a>(&self, job: &Cx<'a>, frames: std::ops::Range<u64>) -> Result<MovieGops<'a>> {
        let end = frames.end;
        self.opening(job, frames, None)?.finish(true, || self.make(job, end, true))
    }

    fn initial_run<'a>(&self, job: &Cx<'a>, tracks: &MovieTracks, opening: MovieOpening<'a>, fresh: Option<u64>) -> Result<MovieGops<'a>> {
        if tracks.brand == Brand::Mp4
            && let Some(end) = fresh.filter(|&end| end < tracks.total)
        {
            // Recompute the lane count for the actual prefix. Never carry
            // a rate controller or a submitted picture across a replay seam.
            let first = opening.into_first().and_then(|mut encoder| encoder.shorten_unstarted(end).then_some(encoder));
            return self.opening(job, 0..end, first)?.finish(true, || self.make(job, end, true));
        }
        opening.finish(fresh.is_some(), || self.make(job, tracks.total, true))
    }

    fn start<'a>(
        &self,
        job: &Cx<'a>,
        comp: &Comp,
        tracks: &MovieTracks,
        workers: usize,
        external: Option<crate::hardware::Hardware<'a>>,
    ) -> Result<MovieOpening<'a>> {
        if let Some(encoder) = external {
            // The helper owns one continuous stream. Admission excluded replay before open.
            let stream: Box<dyn VideoEncoder + '_> = Box::new(encoder);
            Ok(crate::gop::Opening::serial(vec![stream]))
        } else if tracks.brand == Brand::Mov {
            // MOV frames are independent.
            Ok(crate::gop::Opening::serial((0..workers).map(|_| self.make(job, tracks.total, false)).collect::<Result<Vec<_>>>()?))
        } else {
            let opening = self.opening(job, 0..tracks.total, None)?;
            if job.output.format == OutputFormat::Hevc {
                job.admit_hevc_rows(comp, (self.w, self.h));
            }
            Ok(opening)
        }
    }
}

// Inspect only continuous histories. Do not expose the candidate cache,
// software preset or worker grant to an automatic provider on a miss.
fn preferred_movie<'a>(job: &Cx<'a>, comp: &Comp, w: u32, h: u32, total: u64) -> Option<(MovieSetup<'a>, MovieOpening<'a>, crate::kept::Preferred)> {
    let store = crate::kept::before_hardware(job, total)?;
    let mut trial = job.history_candidate();
    trial.kept.set(store).ok()?;
    trial.rate_reuse = job.rate_reuse;
    if let Some(host) = job.job.expr {
        let plan = crate::ExportPlan::resolve(comp, job.settings, job.output, job.project.settings.bit_depth);
        trial.planned_expr.get_or_init(|| plan.expression_graph(&trial.project, trial.job.comp, host));
    }
    let setup = prepare_movie(&trial, comp, w, h, total, false).ok()?;
    let rate = setup.tracks.rate;
    let threads = setup.limits.h264;
    crate::preset::admit(&trial, comp, (w, h), rate, total, threads, false);
    let encoders =
        MovieEncoders { w, h, rate, codes: setup.codes, channels: setup.channels, keyint: setup.keyint, even: false, threads, gop_pool: setup.limits.gop_pool };
    // Opening the software header must not select a rendering path.
    let opening = encoders.opening(&trial, 0..total, None).ok()?;
    let initial = opening.first().ok()?;
    let (_, stream) = movie_stream(&trial, comp, &setup.tracks, setup.keyint, false, initial.as_ref());
    let ready = stream?.preferred(rate.den, initial.media_start().unwrap_or(0))?;
    let on = trial.choice()?.renderer;
    if job.choice().is_some_and(|choice| choice.renderer != on) {
        return None;
    }
    job.kept.set(trial.kept.take()?).ok()?;
    if let Some(decision) = trial.h264_auto.take() {
        let _ = job.h264_auto.set(decision);
    }
    job.decide_as_kept(on);
    Some((setup, opening, ready))
}

pub(crate) async fn movie(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>, mut companions: Option<&mut dyn Av1Muxes>) -> Result<Report> {
    check_movie_stop(job)?;
    if companions.is_none()
        && let Some(link) = job.source_link.as_deref()
        && let Some((entry, delay)) = link.complete_track(st.total)
    {
        let window = crate::admission::admit_remux(job, comp, st.total)?;
        let setup = prepare_mux(job, comp, w, h, st.total, window)?;
        let mut packets = link.packets();
        let report = write_ready_avc(job, comp, st, setup, entry, delay, |_| {
            let sample = packets.next().flatten().ok_or_else(|| enc("missing linked AVC sample"))?;
            Ok((sample, false))
        })?;
        let _ = job.linked_samples.set(st.total);
        let _ = job.passed_through.set("remuxed original samples");
        return Ok(report);
    }
    // AVC and HEVC companions mirror the leader's MP4 writes, including
    // on a whole-history replay. AV1 has its own packet fanout policy.
    if let Some((setup, opening, ready)) = preferred_movie(job, comp, w, h, st.total) {
        // A damaged or cancelled replay is terminal. Never open hardware
        // after choosing even one stored packet.
        return write_movie_stream(job, comp, st, &mut companions, setup, Some((opening, ready)))
            .await?
            .ok_or_else(|| enc("cached video unexpectedly declined"));
    }
    // A declined attempt has dropped the provider, grants, speculative frames
    // and GPU leases. Readmit from scratch for the built-in encoder's input.
    for try_external in [true, false] {
        check_movie_stop(job)?;
        let setup = prepare_movie(job, comp, w, h, st.total, try_external)?;
        let receipt = setup.external.as_ref().map(crate::hardware::Hardware::receipt);
        if let Some(movie) = &mut st.movie {
            movie.select(receipt.as_ref(), try_external);
        }
        let attempt = setup.attempt;
        let result = movie_attempt(job, comp, st, &mut companions, setup).await;
        if let Some((started, mut attempt)) = attempt
            && let Some(movie) = &mut st.movie
        {
            // Retain the first open even when select() clears its probe on retry.
            if matches!(result, Ok(None)) {
                attempt.discarded_seconds = Some(started.elapsed().as_secs_f64());
            }
            movie.record_attempt(attempt);
        }
        let result = match result {
            Ok(None) => continue,
            Ok(Some(report)) => Ok(report),
            Err(error) => Err(error),
        };
        // Also retain the attempted encoder in diagnostics on terminal failure.
        if let Some(receipt) = receipt {
            job.note_hardware(Ok(receipt));
        }
        return result;
    }
    Err(enc("built-in movie encoder declined the export"))
}

/// Prefer the job's own validated pictures to revision inputs. Preserve
/// this order on both the first batch and overlapped prefetch.
async fn movie_batch(
    job: &Cx<'_>,
    comp: &Comp,
    ks: Vec<u64>,
    held: &crate::pipeline::Held<Pixels>,
    (channels, w, h): (Channels, u32, u32),
    input: Input,
    #[cfg(not(target_arch = "wasm32"))] revisions: Option<&crate::kept::Inputs<'_, '_, '_>>,
) -> Vec<Arc<Pixels>> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(cycle) = &job.frontier_cycle
        && let Some(batch) = cycle.batch(job, &ks, (channels, w, h), input).await
    {
        return batch;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let cache = job.frontier_pictures.as_ref().filter(|p| p.accepts(input, (w, h)));
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pictures) = cache {
        if let Some(hit) = pictures.batch(&ks) {
            return hit;
        }
        let batch = job.movie_frames(comp, ks.clone(), held, (channels, w, h), input).await;
        pictures.capture(&ks, &batch);
        return batch;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(revisions) = revisions
        && let Some(batch) = revisions.batch(&ks, held).await
    {
        return batch;
    }
    job.movie_frames(comp, ks, held, (channels, w, h), input).await
}

/// Mux a complete borrowed AVC sequence without constructing a video
/// encoder. Both producers retain their packet backing until the last write.
fn write_ready_avc<'p>(
    job: &Cx,
    comp: &Comp,
    st: &mut State<'_>,
    setup: MuxSetup,
    entry: SampleEntry,
    delay: Option<i64>,
    mut packet_at: impl FnMut(u64) -> Result<(WriteSample<'p>, bool)>,
) -> Result<Report> {
    let MuxSetup { tracks, window, span_end, mut cursor, samples } = setup;
    let MovieTracks { rate, movie_ts, total, w, h, .. } = tracks;
    let with_audio = tracks.audio.is_some();
    check_movie_stop(job)?;
    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    let first = job.timed(Stage::Write, || job.create(&path))?;
    let mut file = Broadcast { first, copies: Vec::new() };
    let mut opts = WriterOptions::new(Brand::Mp4);
    opts.movie_timescale = movie_ts;
    let t = Instant::now();
    let mux = fragment::Mux::new(&mut file, opts, job.options.fragmented_mp4, total).map_err(mux_err);
    job.add_time(Stage::Write, t);
    let mut mux: Writer = mux?;
    let (video, mut audio) = tracks.add(job, comp, entry, delay, &mut mux)?;
    let mut at = 0;
    while let Some(end) = window.next_end(at, total) {
        audio.drain(job, &mut mux)?;
        job.timed(Stage::Write, || -> Result<()> {
            for index in at..end {
                check_movie_stop(job)?;
                let (sample, replay) = packet_at(index)?;
                mux.write_sample(video, sample).map_err(mux_err)?;
                if replay {
                    job.wrote_replay(1);
                }
            }
            Ok(())
        })?;
        let until = if end == total { span_end } else { job.settings.frame_time(comp, end) };
        audio.until(job, &mut mux, until, &mut cursor)?;
        st.advance(end - at)?;
        at = end;
    }
    check_movie_stop(job)?;
    audio.finish(job, &mut mux, samples)?;
    job.timed(Stage::Write, || mux.finish().map_err(mux_err).and_then(|out| out.flush().map_err(mux_err)))?;
    check_movie_stop(job)?;
    let bytes = job.timed(Stage::Write, || file.first.finish())?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}

/// None only for a proven pre-dispatch refusal, before progress, output or
/// companions. A missing first packet says nothing about submitted input.
async fn movie_attempt<'a>(
    job: &Cx<'a>,
    comp: &Comp,
    st: &mut State<'_>,
    companions: &mut Option<&mut dyn Av1Muxes>,
    setup: MovieSetup<'a>,
) -> Result<Option<Report>> {
    #[cfg(not(target_arch = "wasm32"))]
    if companions.is_none()
        && job.cut_groups.is_none()
        && let Some(winner) = matched::select(job, comp, &setup).await
    {
        return winner.write(job, comp, st, setup).map(Some);
    }
    if companions.is_none()
        && job.hevc_vfr.is_some()
        && let Some(holds) = job.timed(Stage::Render, || vfr::plan(job, &setup))
    {
        return holds.write(job, comp, st, setup).await.map(Some);
    }
    write_movie_stream(job, comp, st, companions, setup, None).await
}

/// Finalize the primary output before recording reuse and finishing its
/// copies. A failed primary must never produce a successful copy receipt.
fn finish_movie_files(job: &Cx, file: Broadcast<Out<'_>, Mp4Mirror>, companions: &mut Option<&mut dyn Av1Muxes>, linked: u64, saved: u64) -> Result<u64> {
    check_movie_stop(job)?;
    let bytes = job.timed(Stage::Write, || file.first.finish())?;
    if linked > 0 {
        let _ = job.linked_samples.set(linked);
    }
    if saved > 0
        && let Some(stats) = &job.raw_mov_vfr
    {
        let _ = stats.set(saved);
    }
    if let Some(outputs) = companions {
        job.timed(Stage::Write, || outputs.finish_copies(file.copies, bytes));
    }
    Ok(bytes)
}

/// Write fresh packets, extending the kept stream and period capture.
fn write_encoded_packets(
    job: &Cx<'_>,
    stream: Option<&Stream<'_, '_>>,
    rate: FrameRate,
    ps: &[Packet],
    taken: u64,
    recording: &mut Option<period_packets::PeriodPackets>,
    emit: &mut impl FnMut(WriteSample<'_>) -> Result<()>,
) -> Result<()> {
    for p in ps {
        if let Some(stream) = stream {
            stream.add(&p.data, None, p.key, p.cto, taken);
        }
        emit(WriteSample { data: &p.data, duration: rate.den as u32, composition_offset: p.cto, is_sync: p.key })?;
    }
    if let Some(store) = recording {
        store.capture(job, ps);
    }
    Ok(())
}

fn prime_external(beside: &Beside, external: Option<&crate::hardware::Hardware<'_>>) -> bool {
    beside.render_pool().is_some() && external.is_some_and(crate::hardware::Hardware::prefers_early_submit)
}

fn initial_movie_runs<'s, 'c, 'a>(
    stream: Option<&'s Stream<'c, 'a>>,
    ready: Option<crate::kept::Preferred>,
    total: u64,
    ahead: usize,
    step: i64,
    delay: i64,
) -> Result<Runs<'s, 'c, 'a>> {
    match ready {
        Some(ready) => stream.and_then(|s| Runs::preferred(s, step, delay, ready)).ok_or_else(|| enc("cached video entry or clock changed during selection")),
        None => Ok(Runs::movie(stream, total, ahead, step, delay)),
    }
}

fn replay_parallel(first_run: Option<u64>, parallel: bool) -> bool {
    first_run.is_none() && parallel
}

#[cfg(not(target_arch = "wasm32"))]
fn set_raw_cycle<'a>(repeats: &mut Repeats<'a>, fmt: OutputFormat, cycle: Option<&'a crate::frontier::Cycle>) {
    if fmt == OutputFormat::Uncompressed {
        repeats.raw_cycle = cycle;
    }
}

fn first_movie_end(prime: bool, run_end: u64, window: &crate::admission::Window<'_>, opening_end: u64) -> u64 {
    if prime { run_end.min(1) } else { window.movie_end(0, opening_end) }
}

fn report_link_manifest<F: Fn(&[u8]) -> Option<bool>>(manifest: Option<Box<link_manifest::Manifest<F>>>, total: u64) {
    if let Some(probe) = manifest {
        probe.report(total);
    }
}

fn packed_gop_planes(job: &Cx<'_>, replay_parallel: bool, parallel: bool) -> bool {
    (replay_parallel || parallel) && job.gpu_gop_planes()
}

fn avc_link_shadow(fmt: OutputFormat) -> bool {
    fmt == OutputFormat::H264 && std::env::var_os("EFFECTCRAFT_AVC_LINK_SHADOW").is_some_and(|v| v == "1")
}

fn avc_link_whole(stream: bool, even: bool, rate_reuse: crate::kept::RateReuse, link_none: bool, first_run_none: bool) -> bool {
    stream && !even && rate_reuse != crate::kept::RateReuse::Groups && link_none && first_run_none
}

/// Raw holds only run on the plain single-output path: no kept stream,
/// companions, external encoder, reuse slot or period capture beside them.
fn raw_movie_holds(
    job: &Cx<'_>,
    rate: FrameRate,
    stream_none: bool,
    companions_none: bool,
    using_external: bool,
    reuse_none: bool,
    capture_none: bool,
) -> raw_holds::Holds {
    if stream_none && companions_none && !using_external && reuse_none && capture_none { raw_holds::Holds::new(job, rate) } else { raw_holds::Holds::default() }
}

/// Ordinary packet path, including replay and any additional muxers.
async fn write_movie_stream<'a>(
    job: &Cx<'a>,
    comp: &Comp,
    st: &mut State<'_>,
    companions: &mut Option<&mut dyn Av1Muxes>,
    setup: MovieSetup<'a>,
    preferred: Option<(MovieOpening<'a>, crate::kept::Preferred)>,
) -> Result<Option<Report>> {
    check_movie_stop(job)?;
    let fmt = job.output.format;
    let MovieSetup { tracks, channels, codes, span_end, mut cursor, samples, keyint, external, reuse, even, beside, limits, window, .. } = setup;
    let MovieTracks { rate, brand, movie_ts, total, w, h, .. } = tracks;
    let using_external = external.is_some();
    crate::preset::admit(job, comp, (w, h), rate, total, limits.h264, using_external);
    let prime = prime_external(beside, external.as_ref());
    let with_audio = tracks.audio.is_some();
    let workers = limits.mov;
    let encoders = MovieEncoders { w, h, rate, codes, channels, keyint, even, threads: limits.h264, gop_pool: limits.gop_pool };
    let (opening, ready) = match preferred {
        Some((opening, ready)) => (opening, Some(ready)),
        None => (encoders.start(job, comp, &tracks, workers, external)?, None),
    };
    let (plan, stream) = movie_stream(job, comp, &tracks, keyint, even, opening.first()?.as_ref());
    check_movie_stop(job)?;
    let initial = opening.first()?;
    let delay = initial.media_start().unwrap_or(0);
    let link = job.source_link.as_deref().filter(|link| link.compatible(&initial.sample_entry(), delay));
    let mut runs = initial_movie_runs(stream.as_ref(), ready, total, plan.ahead(window.frames), rate.den, delay)?;
    runs.repeat(opening.lanes());
    let runs_plan = movie_runs(job, comp, &tracks, keyint, initial.as_ref(), &mut runs)?;
    let MovieRuns { first_run, mut fresh_end, mut capture } = runs_plan.with_source(link);
    let mut linked = 0;
    let replay_parallel = replay_parallel(first_run, opening.parallel());
    let mut gops = encoders.initial_run(job, &tracks, opening, first_run)?;
    let mut reuse = first_run.and(reuse);
    // Choose Main10 plane sharing before trimming. This input serves every
    // lane, including later fresh runs with different cache opportunities.
    let input = gops.first().input(job.project.settings.bit_depth);
    let run_end = first_run.unwrap_or(0);
    trim_gop_caches(fmt, gops.encoders(), 0..run_end, keyint);
    // Preserve the original packing choice for a later fresh run after replay.
    let packed = packed_gop_planes(job, replay_parallel, gops.parallel());
    let render = |ks| job.gop_frames(comp, ks, (channels, w, h), input, packed);
    let held = crate::pipeline::Held::new();
    #[cfg(not(target_arch = "wasm32"))]
    let revisions = stream
        .as_ref()
        .filter(|_| first_run == Some(total) && !using_external && !gops.parallel())
        .and_then(|stream| stream.revision_inputs(input, (channels, w, h)));
    let batch_frames = async |ks: Vec<u64>| {
        movie_batch(
            job,
            comp,
            ks,
            &held,
            (channels, w, h),
            input,
            #[cfg(not(target_arch = "wasm32"))]
            revisions.as_ref(),
        )
        .await
    };
    // Read as each batch is encoded: Auto's CPU cap settles only once frames have rendered.
    let encode_cap = || if workers > 1 { window_cap(workers, window.frames as usize, job.cpu_cap()) } else { None };
    let encoded = |t| job.add_time(Stage::Encode, t);

    // Only overlapping batches need a separate render budget. Create the
    // future on the worker so deferred readbacks never cross threads.
    let next_frames = async |ks: Vec<u64>| match beside.render_pool() {
        Some(pool) => pool.install(|| effectcraft_render::passes::block_on(batch_frames(ks))),
        None => batch_frames(ks).await,
    };

    // Encode the first batch before creating tracks: encoders finalise their config on frame 1.
    let producer = priors::Producer::new(job, comp, (w, h));
    let mut repeats = Repeats::new(fmt, job.project.settings.bit_depth, job.options.strict_footage, rayon::current_num_threads());
    repeats.producer = producer.as_ref();
    #[cfg(not(target_arch = "wasm32"))]
    set_raw_cycle(&mut repeats, fmt, job.frontier_cycle.as_ref());
    let coalesce = std::env::var_os("EFFECTCRAFT_STREAM_HELD_RUNS").is_some_and(|v| v == "1");
    let streaming = || encoders.streaming(job, comp, beside, input, brand, window.frames);
    // A streaming encoder has its own one-picture queue. Do not render
    // the next window as well when that queue will consume it.
    let prefetch_end = |end, limit| if streaming().is_some() { end } else { window.movie_end(end, limit) };
    // Single-stream encoders overlap each batch with the next render.
    let opening_end = fragment::opening_end(job, using_external, run_end);
    // VT must establish its parameter sets on frame zero. Let the existing
    // one-batch queue render ahead during that round trip. The next batch
    // still ends at the original mux boundary, even on a short movie.
    let first_end = first_movie_end(prime, run_end, &window, opening_end);
    let cq = |enc: &mut Box<dyn VideoEncoder + '_>, px: &Pixels, k| priors::submit(producer.as_ref(), enc.as_mut(), px, k).map(gop_packets);
    let (mut pending, mut ready, seed) = if first_run.is_none() {
        (Vec::new(), Vec::new(), None)
    } else if gops.parallel() {
        let packets = gops.batch(job, 0..first_end, render, cq, |n| st.advance(n)).await?;
        (vec![PacketRun::Once(packets.into_iter().flatten().collect())], Vec::new(), None)
    } else {
        let mut first: Vec<Arc<Pixels>> = batch_frames((0..first_end).collect()).await;
        let next_end = prefetch_end(first_end, opening_end);
        let cap = encode_cap();
        let (pending, ready) = job
            .beside(beside, next_frames((first_end..next_end).collect()), || -> Result<Vec<PacketRun>> {
                let mut pending = Vec::new();
                repeats.encode(gops.encoders(), &mut first, 0, cap, encoded, |run| {
                    // This closure is the slot's only user and runs batches sequentially,
                    // whatever pool it lands in; admission already required one render worker.
                    if reuse.is_some() && !independent_sample(run.packets()) {
                        reuse = None;
                    }
                    run.stage(&mut pending);
                    Ok(())
                })?;
                Ok(pending)
            })
            .await?;
        if let Err(ExportError::Encode(why)) = &pending
            && using_external
            && !job.options.hardware.is_some_and(|hook| hook.requires_hardware_api())
            && gops.first().no_input_dispatched()
        {
            check_movie_stop(job)?;
            job.note_hardware(Err(format!("before first frame dispatch: {why}")));
            return Ok(None);
        }
        let pending = pending?;
        // Keep only the last input until its sample is written. Reject oversized
        // pairs now so they never extend an input's lifetime through track setup.
        let seed = reuse.as_ref().and_then(|_| repeats.serial_seed(first, &pending));
        st.advance(first_end)?;
        (pending, ready, seed)
    };

    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    let first = job.timed(Stage::Write, || job.create(&path))?;
    let copies = companions.as_deref_mut().map_or_else(Vec::new, |outputs| outputs.start(job, gops.first().webm_private().as_deref()));
    let mut file = Broadcast { first, copies };
    let mut opts = WriterOptions::new(brand);
    opts.movie_timescale = movie_ts;
    let t = Instant::now();
    let mux = fragment::Mux::new(&mut file, opts, job.options.fragmented_mp4, total).map_err(mux_err);
    job.add_time(Stage::Write, t);
    let mut mux: Writer = mux?;
    let first = gops.first();
    let entry = first.sample_entry();
    let mut manifest = if avc_link_shadow(fmt) {
        let whole = avc_link_whole(stream.is_some(), even, job.rate_reuse, link.is_none(), first_run.is_none());
        link_manifest::start(&entry, (w, h), rate, delay, whole, with_audio).map(Box::new)
    } else {
        None
    };
    let (vt, mut audio) = tracks.add(job, comp, entry, first.media_start(), &mut mux)?;

    let mut holds = raw_movie_holds(job, rate, stream.is_none(), companions.is_none(), using_external, reuse.is_none(), capture.is_none());
    let mut write_video = |audio: &mut MovieAudio, mux: &mut Writer, video: Video<'_>, recording: &mut Option<period_packets::PeriodPackets>| -> Result<()> {
        audio.drain(job, mux)?;
        job.timed(Stage::Write, || {
            let mut emit = |sample: WriteSample<'_>| -> Result<()> {
                job.verify_master(sample.data, (w, h))?;
                mux.write_sample(vt, sample).map_err(mux_err)?;
                if let Some(outputs) = companions.as_deref_mut() {
                    outputs.sample(job, sample, &window);
                }
                Ok(())
            };
            let (ps, taken) = match video {
                Video::Ready(sample) => return emit(sample),
                Video::Encoded(ps, taken) => (ps, taken),
            };
            write_encoded_packets(job, stream.as_ref(), rate, ps, taken, recording, &mut emit)
        })
    };
    // The sound up to each boundary not yet reached by `end`.
    let mut heard = 0;
    let mut audio_after = |audio: &mut MovieAudio, mux: &mut Writer, end: u64, cursor: &mut i64| -> Result<u64> {
        while let Some(next) = window.next_end(heard, total).filter(|next| *next <= end) {
            let until = if next == total { span_end } else { job.settings.frame_time(comp, next) };
            audio.until(job, mux, until, cursor)?;
            heard = next;
        }
        Ok(heard)
    };
    for run in &pending {
        holds.write(run, first_end, |video| write_video(&mut audio, &mut mux, video, &mut capture))?;
    }
    reuse = reuse.zip(seed).and_then(|(slot, rgba)| {
        let packet = pending.pop()?.into_last()?;
        let capacity = packet.data.capacity();
        slot.replacement(rgba, packet, capacity)
    });
    drop(pending);
    audio_after(&mut audio, &mut mux, first_end, &mut cursor)?;
    let mut i = first_end;
    loop {
        if runs.ended(i) {
            holds.flush(|video| write_video(&mut audio, &mut mux, video, &mut capture))?;
            let tail = job.timed(Stage::Encode, || gops.first().flush())?;
            if using_external && i == total {
                // The checked tail owns its bytes. Close the provider and return both
                // grants before the last sync sample can flush a fragment to a receiver.
                drop((gops, limits));
                write_video(&mut audio, &mut mux, Video::Encoded(&tail, u64::MAX), &mut capture)?;
                if let Some(stream) = &stream {
                    stream.finish();
                }
                break;
            }
            write_video(&mut audio, &mut mux, Video::Encoded(&tail, if i == total { u64::MAX } else { i + 1 }), &mut capture)?;
            if let Some(stream) = &stream {
                stream.finish();
            }
        }
        if i >= total {
            break;
        }
        if i == fresh_end {
            // No queued pictures straddle this closed group. Admitted encoders
            // have no delayed samples to drain at an intermediate seam.
            fresh_end = if let Some(link) = link {
                let before = i;
                let next = link.write(&mut i, total, |sample, taken| {
                    check_movie_stop(job)?;
                    write_video(&mut audio, &mut mux, Video::Ready(sample), &mut None)?;
                    audio_after(&mut audio, &mut mux, taken, &mut cursor)?;
                    st.advance(1)
                })?;
                linked += i - before;
                next
            } else {
                replay_groups(job, &mut i, total, &mut capture, stream.as_ref(), |packet, taken| {
                    // Replayed packets already have a source and must never re-enter either capture.
                    let sample = WriteSample { data: &packet.data, duration: rate.den as u32, composition_offset: packet.cto, is_sync: packet.key };
                    write_video(&mut audio, &mut mux, Video::Ready(sample), &mut None)?;
                    job.wrote_replay(1);
                    audio_after(&mut audio, &mut mux, taken, &mut cursor)?;
                    st.advance(1)
                })?
            };
            check_movie_stop(job)?;
            if i == total {
                // Run the ordinary final flush through runs.ended(total).
                continue;
            }
            // Invalid packets restart fresh through EOF. Both types of
            // prefetch must stop at the next hit, even after a multi-batch miss.
            // ProRes has no inter-picture state. Retain every admitted
            // independent worker and resume at the real display index.
            if brand == Brand::Mp4 {
                drop(gops);
                gops = encoders.groups(job, i..fresh_end)?;
                trim_gop_caches(fmt, gops.encoders(), i..fresh_end, keyint);
            }
        }
        let mut part = runs.next(i);
        if part.replay() {
            let (start, end) = (part.start, part.end);
            let mut advanced = 0;
            part.write_packets(|index, p| {
                check_movie_stop(job)?;
                // The sound that came before it when it was made comes before it now. (What was
                // last in a shorter output need not be last in this one.)
                let taken = if p.after == u32::MAX { end } else { (start + u64::from(p.after)).saturating_sub(1) };
                let mixed = audio_after(&mut audio, &mut mux, taken.min(total), &mut cursor)?;
                if let Some(probe) = &mut manifest {
                    probe.check_mix(start + index, mixed, window.mixed_through(taken, total));
                    probe.observe(start + index, p, taken, window.next_end(start + index, total));
                }
                let sample = WriteSample { data: &p.data, duration: rate.den as u32, composition_offset: p.offset, is_sync: p.key };
                write_video(&mut audio, &mut mux, Video::Ready(sample), &mut None)?;
                // A complete cached stream may be much longer than a GOP.
                let written = index + 1;
                if written - advanced == 64 && i + written < end {
                    st.advance(written - advanced)?;
                    advanced = written;
                }
                Ok(())
            })?;
            // Packet metadata accounts for audio *before* each copied sample.
            // At a window boundary the last sample also completes a mix. A
            // fresh run has no cached first packet to trigger that mix for us.
            audio_after(&mut audio, &mut mux, end, &mut cursor)?;
            st.advance(end - i - advanced)?;
            i = end;
            continue;
        }
        if part.fresh && brand == Brand::Mp4 {
            drop(gops);
            gops = encoders.groups(job, part.start..part.end)?;
            trim_gop_caches(fmt, gops.encoders(), part.start..part.end, keyint);
        }
        let run_end = part.end.min(fresh_end);
        let end = window.movie_end(i, run_end);
        if gops.parallel() {
            let packets = gops.batch(job, i..end, render, cq, |n| st.advance(n)).await?;
            for ps in packets {
                write_video(&mut audio, &mut mux, Video::Encoded(&ps, end), &mut capture)?;
            }
            audio_after(&mut audio, &mut mux, end, &mut cursor)?;
        } else if ready.is_empty()
            && let Some(source) = streaming()
        {
            // With a planner, rendezvous at the conversion grant. The GPU can
            // prepare another picture, but cannot queue it behind a stalled mux.
            let planned = cfg!(all(feature = "pipeline-planner", not(target_arch = "wasm32")));
            let (tx, rx) = std::sync::mpsc::sync_channel(usize::from(!planned));
            let held = &held;
            let produce = async move {
                let frames = (i..end).collect::<Vec<_>>();
                job.send_plane_runs(comp, &frames, held, (w, h), source, |indices, picture| {
                    plane_runs::send(indices, coalesce, |run| tx.send((run, Arc::clone(picture))).is_ok())
                })
            };
            // Borrow the existing reservation across the entire scoped join.
            // On error dropping rx wakes a blocked producer before the window retires.
            #[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
            let mut plan = crate::credits::pipeline::Planner::packed(&window, i..end, window.next_end(i, total).filter(|_| with_audio));
            let (encoded_end, rendered) = job
                .beside(beside, produce, || -> Result<u64> {
                    let mut submit = |k, picture: &Arc<Pixels>| {
                        if coalesce {
                            check_movie_stop(job)?;
                        }
                        job.timed(Stage::Encode, || priors::submit_shared(producer.as_ref(), gops.first().as_mut(), picture, k))
                    };
                    #[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
                    {
                        plane_runs::drain(&mut plan, rx.into_iter(), end, &mut submit, |k, packets, boundary| {
                            write_video(&mut audio, &mut mux, Video::Encoded(&packets, k + 1), &mut capture)?;
                            boundary.map(|at| audio_after(&mut audio, &mut mux, at, &mut cursor)).transpose()
                        })
                    }
                    #[cfg(any(not(feature = "pipeline-planner"), target_arch = "wasm32"))]
                    {
                        let mut next = i;
                        for (run, picture) in rx {
                            if !plane_runs::in_sequence(&run, next, end) {
                                return Err(enc("out-of-order packed frame"));
                            }
                            for k in run {
                                let packets = submit(k, &picture)?;
                                next += 1;
                                write_video(&mut audio, &mut mux, Video::Encoded(&packets, next), &mut capture)?;
                            }
                        }
                        Ok(next)
                    }
                })
                .await?;
            let written = encoded_end?;
            rendered?;
            if written != end {
                return Err(enc("incomplete packed frame batch"));
            }
            #[cfg(any(not(feature = "pipeline-planner"), target_arch = "wasm32"))]
            audio_after(&mut audio, &mut mux, end, &mut cursor)?;
            st.advance(end - i)?;
        } else {
            let next_end = prefetch_end(end, run_end);
            if ready.is_empty() {
                ready = batch_frames((i..end).collect()).await;
            }
            let mut frames = std::mem::take(&mut ready);
            let cap = encode_cap();
            let (done, next) = job
                .beside(beside, next_frames((end..next_end).collect()), || -> Result<()> {
                    if reuse.is_some() {
                        encode_reusing(job, producer.as_ref(), gops.first().as_mut(), &mut reuse, frames, i, |ps| {
                            write_video(&mut audio, &mut mux, Video::Encoded(ps, end), &mut capture)
                        })?;
                    } else {
                        repeats.encode(gops.encoders(), &mut frames, i, cap, encoded, |run| {
                            holds.write(&run, end, |video| write_video(&mut audio, &mut mux, video, &mut capture))
                        })?;
                    }
                    audio_after(&mut audio, &mut mux, end, &mut cursor)?;
                    Ok(())
                })
                .await?;
            done?;
            ready = next;
            st.advance(end - i)?;
        }
        i = end;
    }
    audio_after(&mut audio, &mut mux, total, &mut cursor)?;
    audio.until(job, &mut mux, span_end, &mut cursor)?;
    audio.finish(job, &mut mux, samples)?;
    let t = Instant::now();
    let finished = mux.finish().map_err(mux_err).and_then(|out| out.flush().map_err(mux_err));
    job.add_time(Stage::Write, t);
    finished?;
    #[cfg(not(target_arch = "wasm32"))]
    runs.finish_file()?;
    let bytes = finish_movie_files(job, file, companions, linked, holds.saved)?;
    report_link_manifest(manifest, total);
    Ok(Some(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() }))
}

#[cfg(test)]
mod tests {
    use effectcraft_raster::yuv::{UNIT8, rgba_to_yuv420, round_pos};

    use super::*;

    #[test]
    fn aac_preflight_rejects_impossible_targets_and_invalid_layouts() {
        for (sr, channels) in [(22_050, 2), (48_001, 1), (48_000, 3)] {
            let output = OutputModule { audio_sample_rate: sr, audio_channels: channels, ..Default::default() };
            assert!(matches!(prepare_audio(Brand::Mp4, &output, 1, sr), Err(ExportError::Unsupported(_))));
        }
    }

    #[test]
    fn aac_ntsc_windows_share_one_48k_edit_and_one_priming_interval() {
        let rate = FrameRate::FPS_29_97;
        let sr = 48_000;
        let output = OutputModule { audio_sample_rate: sr, audio_channels: 2, ..Default::default() };
        let clock = movie_clock(rate, Some(sr)).unwrap();
        let boundary = |i| rate.tick_of(i).to_units_floor(i64::from(sr)) as usize;
        // A nonzero start exposes the carry lost by rounding each block separately.
        let count = boundary(8) - boundary(1);
        let open = || prepare_audio(Brand::Mp4, &output, count as u64, clock).unwrap();
        let (Audio::Aac(mut stream), track) = open() else { panic!() };
        let (Audio::Aac(mut reference), _) = open() else { panic!() };
        let pcm: Vec<_> = (0..2 * count).map(|i| (i % 113) as f32 / 128.0 - 0.5).collect();
        let mut packets = Vec::new();
        for i in 1..8 {
            let at = |k| 2 * (boundary(k) - boundary(1));
            packets.extend(encode_aac(&mut stream, &pcm[at(i)..at(i + 1)], 2));
        }
        packets.extend(stream.flush().into_iter().map(|au| (au, AAC_FRAME)));
        let mut whole = encode_aac(&mut reference, &pcm, 2);
        whole.extend(reference.flush().into_iter().map(|au| (au, AAC_FRAME)));
        assert!(packets == whole);
        let [edit] = track.edits.as_slice() else { panic!() };
        assert_eq!(edit.media_time, i64::from(stream.priming_samples()));
        assert_eq!(edit.segment_duration * u64::from(sr), count as u64 * u64::from(clock));
        let plan = || AacPlan::new(&track, clock, i64::from(stream.priming_samples())).unwrap();
        let mut short = plan();
        short.submit(&packets[1..]).unwrap();
        assert!(short.finish(count as u64).is_err());
        let mut shifted = plan();
        shifted.submit(&packets).unwrap();
        assert!(shifted.finish(count as u64 + 1).is_err());
        let mut exact = plan();
        for batch in packets.chunks(3) {
            exact.submit(batch).unwrap();
        }
        assert!(exact.submit(&packets[..1]).is_err());
        exact.finish(count as u64).unwrap();
    }

    #[test]
    fn high_rate_aac_edit_and_roll_group_cover_a_partial_tail() {
        let sr = 96_000;
        let output = OutputModule { audio_sample_rate: sr, audio_format: AudioFormat::F32, audio_channels: 1, ..Default::default() };
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.movie_timescale = movie_clock(FrameRate::FPS_29_97, Some(sr)).unwrap();
        let count = craft_audio::aac::FRAME_LEN + 1;
        let (audio, track) = prepare_audio(Brand::Mp4, &output, count as u64, opts.movie_timescale).unwrap();
        let Audio::Aac(mut encoder) = audio else { panic!("expected AAC") };
        let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), opts).unwrap();
        let at = mux.add_track(track).unwrap();
        let mut packets = encoder.encode(&[&vec![0.0; count]]);
        packets.extend(encoder.flush());
        for data in &packets {
            mux.write_sample(at, WriteSample { data, duration: AAC_FRAME, composition_offset: 0, is_sync: true }).unwrap();
        }
        let bytes = mux.finish().unwrap().into_inner();
        let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
        let audio = &movie.tracks[0];
        assert_eq!(audio.timescale, sr);
        let edit = audio.edits[0];
        assert_eq!(edit.media_time, i64::from(encoder.priming_samples()));
        assert_eq!(edit.segment_duration * u64::from(sr), count as u64 * u64::from(movie.timescale));
        let roll = audio.sample_groups.iter().find(|g| g.grouping_type == FourCc(*b"roll")).unwrap();
        assert_eq!(roll.runs, [(packets.len() as u32, 1)]);
        assert_eq!(roll.descriptions, [(-1i16).to_be_bytes().to_vec()]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn encoder_pressure_reduces_parallelism_without_waiting_for_the_parent() {
        let acquire = |workers, bytes| (workers <= 5 && bytes <= 32).then_some((workers, bytes));
        let (threads, overlap, grant) = EncoderWork::PrivatePool.admit(2, 4, 32, acquire);
        assert!(overlap && threads > 1 && threads < 4);
        assert_eq!(grant, Some((2 + 1 + threads, 32)));
        let (mov, overlap, grant) = EncoderWork::MovWindow.admit(2, 4, 16, acquire);
        assert!(overlap && mov > 1 && mov < 4);
        assert_eq!(grant, Some((2 + mov, 16 * mov)));
        // A partial grant cannot cover the scheduler's original lane count.
        let (groups, _, _) = EncoderWork::ClosedGroups.admit(2, 4, 16, acquire);
        assert_eq!(groups, 1);
        for work in [EncoderWork::PrivatePool, EncoderWork::MovWindow, EncoderWork::ClosedGroups, EncoderWork::Hardware] {
            assert_eq!(work.admit(2, 4, 32, |_, _| None::<()>), (1, false, None));
        }
    }

    #[test]
    fn h264_presets_preserve_rate_control_and_only_speed_removes_reordering() {
        use craft_video::h264::{EncoderConfig, Preset};
        let defaults = EncoderConfig::new(640, 360, 30, 1);
        let mut om = OutputModule::default();
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let config = |om: &OutputModule| h264_config(640, 360, FrameRate::new(30, 1), om, codes, None, om.h264_preset);
        let balanced = config(&om);
        assert_eq!((balanced.preset, balanced.bframes), (defaults.preset, defaults.bframes));
        om.h264_preset = H264Preset::Speed;
        let speed = config(&om);
        assert_eq!((speed.preset, speed.bframes, speed.rate), (Preset::Speed, 0, balanced.rate));
        om.h264_preset = H264Preset::Quality;
        let quality = config(&om);
        assert_eq!((quality.preset, quality.bframes, quality.rate), (Preset::Quality, defaults.bframes, balanced.rate));
    }

    #[test]
    fn h264_worker_limit_keeps_the_automatic_picture_layout() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        for height in [2, 64, 66, 1080, u32::MAX] {
            let cfg = h264_config(640, height, FrameRate::new(30, 1), &OutputModule::default(), codes, Some(1), H264Preset::Balanced);
            assert_eq!(cfg.threads, 1);
            let rows = height.div_ceil(16) as usize;
            assert_eq!(cfg.slices, cores.min(rows.div_ceil(4)));
        }
    }

    /// The encoder's own automatic layout (`threads` left `None`) is the reference: an overlapped
    /// export with a worker limit must write the same stream whatever the limit is.
    #[test]
    fn h264_worker_limit_does_not_change_the_packets() {
        let (w, h) = (160usize, 144usize);
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let frames: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = (0..8usize)
            .map(|k| {
                let y = (0..w * h).map(|i| ((i % w) * 3 + (i / w) * 5 + k * 17) as u8).collect();
                let u = (0..cw * ch).map(|i| ((i % cw) * 7 + k * 11) as u8).collect();
                let v = (0..cw * ch).map(|i| ((i / cw) * 9 + k * 13) as u8).collect();
                (y, u, v)
            })
            .collect();
        let encode = |threads: Option<usize>| {
            let cfg = h264_config(w as u32, h as u32, FrameRate::new(30, 1), &OutputModule::default(), codes, threads, H264Preset::Balanced);
            let mut enc = craft_video::h264::Encoder::new(cfg).expect("encoder");
            let mut packets = vec![];
            for (k, (y, u, v)) in frames.iter().enumerate() {
                let frame = craft_video::h264::YuvFrame { y, u, v, y_stride: w, uv_stride: cw };
                packets.extend(enc.try_encode(&frame, k as i64).expect("encode"));
            }
            packets.extend(enc.flush());
            packets.into_iter().map(|p| (p.data, p.keyframe, p.pts, p.dts)).collect::<Vec<_>>()
        };
        let automatic = encode(None);
        assert!(!automatic.is_empty());
        for limit in [1, 3, 4] {
            assert_eq!(encode(Some(limit)), automatic, "{limit} workers");
        }
    }

    #[test]
    fn mov_window_matches_serial_packets_in_frame_order() {
        let mut frames: Vec<_> = (0..3).map(|k| Pixels::Rgba((0..32 * 16 * 4).map(|i| (i + k * 37) as u8).collect())).collect();
        for raw in [false, true] {
            let make = || -> Box<dyn VideoEncoder> {
                if raw {
                    Box::new(crate::uncompressed::Raw::new(32, 16, true).unwrap())
                } else {
                    Box::new(ProRes::new(32, 16, ProResProfile::Hq, Channels::Rgba, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 }))
                }
            };
            let mut serial = make();
            let mut workers: Vec<_> = (0..frames.len()).map(|_| make()).collect();
            let packets = encode_window(&mut workers, &mut frames, |v, px, k| v.encode(px, k as u64));
            assert_eq!(packets.len(), frames.len());
            for (k, actual) in packets.into_iter().enumerate() {
                let expected = serial.encode(&frames[k], k as u64).unwrap();
                let actual = actual.unwrap();
                assert_eq!(actual.len(), expected.len());
                assert_eq!((&actual[0].data, actual[0].key, actual[0].cto), (&expected[0].data, expected[0].key, expected[0].cto));
            }
        }
    }

    #[test]
    fn mov_window_keeps_errors_in_place_and_limits_large_frames() {
        let rgba = |w, h| mov_workers(w, h, Some(ProResProfile::Hq), true);
        assert_eq!(rgba(u32::MAX, u32::MAX), 1);
        assert!(rgba(1920, 1080) > rgba(3840, 2160));
        let workers = rgba(2560, 1600);
        assert!(workers * 2560 * 1600 * (8 + 12) < 192 * 1024 * 1024);
        assert!(workers < mov_workers(2560, 1600, None, true));
        assert!(workers < mov_workers(2560, 1600, Some(ProResProfile::Hq), false));
        // Only the second worker requires a longer row. Reusing the first encoder would hide the error.
        let mut workers: Vec<Box<dyn VideoEncoder>> = (1..=3).map(|w| Box::new(crate::uncompressed::Raw::new(w, 1, false).unwrap()) as _).collect();
        let mut frames = [Pixels::Rgba(vec![1; 4]), Pixels::Rgba(vec![2; 4])];
        let results = encode_window(&mut workers, &mut frames, |v, px, k| v.encode(px, 5 + k as u64));
        assert!(matches!(results.as_slice(), [Ok(_), Err(ExportError::Encode(_))]));
    }

    /// Packets name the encoder that made them and the frame number it was given.
    struct Numbered(u8);

    impl VideoEncoder for Numbered {
        fn sample_entry(&self) -> SampleEntry {
            SampleEntry::prores(FourCc(*b"apcn"), 1, 1)
        }
        fn input(&self, _: BitDepth) -> Input {
            Input::Rgba8
        }
        fn encode(&mut self, _: &Pixels, index: u64) -> Result<Vec<Packet>> {
            Ok(vec![Packet { data: vec![self.0, index as u8], key: true, cto: 0 }])
        }
        fn flush(&mut self) -> Result<Vec<Packet>> {
            Ok(vec![])
        }
    }

    #[test]
    fn serial_seed_takes_the_last_held_picture_and_packet_without_copying() {
        let mut repeats = Repeats::new(OutputFormat::ProRes, BitDepth::Bpc8, true, 1);
        let bytes = vec![42; 32];
        let input = bytes.as_ptr();
        let picture = Arc::new(Pixels::Rgba(bytes));
        let packet = Arc::new(Packet { data: vec![9; 16], key: true, cto: 0 });
        let output = packet.data.as_ptr();
        repeats.last = Some((picture.clone(), packet.clone()));
        let pending = PacketRun::Held(packet, 2);
        let seed = repeats.serial_seed(vec![picture.clone(), picture], std::slice::from_ref(&pending)).unwrap();
        let taken = pending.into_last().unwrap();
        assert_eq!(seed.as_ptr(), input);
        assert_eq!(taken.data.as_ptr(), output);
    }

    #[test]
    fn raw_argb_transfers_moving_pictures_but_preserves_a_held_renderer_tail() {
        let (w, h) = (129, 71);
        let make = || crate::uncompressed::Raw::new(w, h, true).unwrap();
        for cap in [Some(1), None] {
            let mut encoders: Vec<Box<dyn VideoEncoder>> = (0..3).map(|_| Box::new(make()) as _).collect();
            let mut reference = make();
            let mut repeats = Repeats::new(OutputFormat::Uncompressed, BitDepth::Bpc8, true, 3);
            let mut frames = Vec::new();
            let mut pointers = Vec::new();
            let mut expected = Vec::new();
            for k in 0..12 {
                let mut rgba = vec![0; (w * h * 4) as usize];
                let at = (w as usize * 31 + k) * 4;
                rgba[at..at + 4].copy_from_slice(&[11, 22, 33, k as u8]);
                // A lone straight red component in the last partial block.
                rgba[(w * h * 4) as usize - 4] = 99;
                pointers.push(rgba.as_ptr());
                let frame = Arc::new(Pixels::Rgba(rgba));
                expected.extend(reference.encode(&frame, k as u64).unwrap());
                frames.push(frame);
            }
            let tail = Arc::clone(frames.last().unwrap());
            frames.push(Arc::clone(&tail));
            expected.extend(reference.encode(&tail, 12).unwrap());
            let mut pending = Vec::new();
            repeats
                .encode(
                    &mut encoders,
                    &mut frames,
                    0,
                    cap,
                    |_| {},
                    |run| {
                        run.stage(&mut pending);
                        Ok(())
                    },
                )
                .unwrap();
            let got: Vec<_> = pending.iter().flat_map(PacketRun::samples).flatten().collect();
            assert_eq!(got.len(), expected.len());
            for (packet, oracle) in got.iter().zip(&expected) {
                assert_eq!((&packet.data, packet.key, packet.cto), (&oracle.data, oracle.key, oracle.cto));
            }
            for (packet, pointer) in got.iter().zip(&pointers[..11]) {
                assert_eq!(packet.data.as_ptr(), *pointer);
            }
            assert_ne!(got[11].data.as_ptr(), pointers[11]);
            assert_eq!(got[11].data.as_ptr(), got[12].data.as_ptr());
            assert_eq!(reference.encode(&tail, 13).unwrap()[0].data, expected[11].data);
        }
    }

    #[test]
    fn held_mov_samples_share_the_staged_payload_across_batches_and_keep_the_cut_index() {
        let mut encoders: Vec<Box<dyn VideoEncoder>> = vec![Box::new(Numbered(0))];
        let mut repeats = Repeats::new(OutputFormat::Uncompressed, BitDepth::Bpc8, true, 1);
        let pose = Arc::new(Pixels::Rgba(vec![42; 4]));
        let mut first = vec![pose.clone(); 12];
        let mut second = [pose.clone(), pose, Arc::new(Pixels::Rgba(vec![17; 4]))];
        let mut pending = Vec::new();
        let second_start = first.len() as u64;
        for (start, frames) in [(0, first.as_mut_slice()), (second_start, second.as_mut_slice())] {
            repeats
                .encode(
                    &mut encoders,
                    frames,
                    start,
                    None,
                    |_| {},
                    |run| {
                        run.stage(&mut pending);
                        Ok(())
                    },
                )
                .unwrap();
        }
        let samples: Vec<_> = pending.iter().flat_map(PacketRun::samples).flatten().collect();
        let cut = first.len() + second.len() - 1;
        assert_eq!(samples.len(), cut + 1);
        assert!(samples[..cut].iter().all(|p| std::ptr::eq(p.data.as_ptr(), samples[0].data.as_ptr())));
        assert_eq!(samples[cut].data[1] as usize, cut);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn nonadjacent_raw_samples_keep_their_padded_allocation_across_windows() {
        use std::sync::OnceLock;

        let mut encoders: Vec<Box<dyn VideoEncoder>> = vec![Box::new(crate::uncompressed::Raw::new(3, 2, false).unwrap())];
        let (a, b) = (OnceLock::new(), OnceLock::new());
        let red = Arc::new(Pixels::Rgba([255, 0, 0, 255].repeat(6)));
        let blue = Arc::new(Pixels::Rgba([0, 0, 255, 255].repeat(6)));
        let mut staged = Vec::new();
        let mut stage = |run: PacketRun| {
            run.stage(&mut staged);
            Ok(())
        };
        let first = [red.clone(), blue.clone(), red.clone()];
        encode_raw_cycle(&mut encoders, &first, 0, &[&a, &b, &a], Some(1), |_| {}, &mut stage).unwrap();
        encode_raw_cycle(&mut encoders, &[blue, red], 3, &[&b, &a], Some(1), |_| panic!("encoded a known pose"), stage).unwrap();
        let samples: Vec<_> = staged.iter().flat_map(PacketRun::samples).flatten().collect();
        assert_eq!(samples.len(), first.len() + 2);
        for (i, sample) in samples.iter().enumerate() {
            assert!(std::ptr::eq(*sample, samples[i % 2]));
            let expected = encoders[0].encode(&first[i % 2], i as u64).unwrap();
            assert_eq!(sample.data, expected[0].data);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn prores_equal_inputs_share_workers_and_carry_only_the_last_allocation() {
        let workers = |repeats: &mut Repeats, frames: &mut [Arc<Pixels>]| {
            let mut encoders: Vec<Box<dyn VideoEncoder>> = (0..3).map(|id| Box::new(Numbered(id)) as _).collect();
            let mut ids = Vec::new();
            repeats
                .encode(
                    &mut encoders,
                    frames,
                    0,
                    None,
                    |_| {},
                    |run| {
                        ids.extend(run.samples().map(|ps| ps[0].data[0]));
                        Ok(())
                    },
                )
                .unwrap();
            ids
        };
        let picture = |v| Arc::new(Pixels::Rgba(vec![v; 2048]));
        let mut repeats = Repeats::new(OutputFormat::ProRes, BitDepth::Bpc8, true, 3);
        let last = picture(4);
        // Two distinct equal allocations followed by a run mixing equality and pointer identity.
        let mut first = [picture(3), picture(3), picture(4), last.clone(), last.clone()];
        assert_eq!(workers(&mut repeats, &mut first), [0, 0, 1, 1, 1]);
        let next = picture(4);
        assert_eq!(workers(&mut repeats, &mut [last, picture(4), next.clone()]), [1, 1, 1]);
        assert_eq!(workers(&mut repeats, &mut [next]), [1]);
        assert!(repeats.last.is_none());
        for (format, depth, strict, threads) in [
            (OutputFormat::Uncompressed, BitDepth::Bpc8, true, 3),
            (OutputFormat::H264, BitDepth::Bpc8, true, 3),
            (OutputFormat::ProRes, BitDepth::Bpc16, true, 3),
            (OutputFormat::ProRes, BitDepth::Bpc8, true, 1),
            (OutputFormat::ProRes, BitDepth::Bpc8, false, 3),
        ] {
            assert_eq!(workers(&mut Repeats::new(format, depth, strict, threads), &mut [picture(1), picture(1)]), [0, 1]);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn prores_holds_cross_single_picture_batches_until_an_unprobed_alpha_change() {
        let mut encoders: Vec<Box<dyn VideoEncoder>> = vec![Box::new(Numbered(0))];
        let mut repeats = Repeats::new(OutputFormat::ProRes, BitDepth::Bpc8, true, 2);
        let mut indices = Vec::new();
        let hold = 12;
        for index in 0..=hold {
            let mut bytes = vec![255; 2048];
            if index == hold {
                bytes[1903] = 254;
            }
            // The renderer owns the tail past this encode, but each frame
            // comes from a distinct allocation, including the last change.
            let tail = Arc::new(Pixels::Rgba(bytes));
            let mut frames = [Arc::clone(&tail)];
            repeats
                .encode(
                    &mut encoders,
                    &mut frames,
                    index,
                    None,
                    |_| {},
                    |run| {
                        indices.extend(run.samples().map(|ps| u64::from(ps[0].data[1])));
                        Ok(())
                    },
                )
                .unwrap();
        }
        assert_eq!(indices.len() as u64, hold + 1);
        assert!(indices[..hold as usize].iter().all(|&k| k == 0));
        assert_eq!(indices.last(), Some(&hold));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn prores_repeated_packets_match_fresh_encodes_even_with_a_late_change() {
        use ProResProfile::*;
        for profile in [Proxy, Lt, Standard, Hq, P4444, P4444Xq] {
            let channels = if profile.is_4444() { Channels::Rgba } else { Channels::Rgb };
            let make = || ProRes::new(32, 16, profile, channels, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
            let pixels = vec![255; 32 * 16 * 4];
            let mut changed = pixels.clone();
            // One component in the last row, outside the cheap probes.
            changed[15 * 32 * 4 + if profile.is_4444() { 3 } else { 0 }] = 0;
            let mut frames = [pixels.clone(), pixels, changed].map(|p| Arc::new(Pixels::Rgba(p)));
            let mut reference = make();
            let expected: Vec<_> = frames.iter().enumerate().map(|(i, p)| reference.encode(p, i as u64).unwrap().remove(0)).collect();
            for cap in [None, Some(1)] {
                let mut encoders: Vec<Box<dyn VideoEncoder>> = vec![Box::new(make()), Box::new(make())];
                let mut repeats = Repeats::new(OutputFormat::ProRes, BitDepth::Bpc8, true, 2);
                let mut actual = Vec::new();
                repeats
                    .encode(
                        &mut encoders,
                        &mut frames,
                        0,
                        cap,
                        |_| {},
                        |run| {
                            actual.extend(run.samples().flatten().cloned());
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!(actual.len(), expected.len());
                for (a, b) in actual.iter().zip(&expected) {
                    assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "{profile:?}, cap {cap:?}");
                }
            }
        }
    }

    #[test]
    fn deep_prores_comparison_requires_every_plane_and_the_frame_description() {
        let frame = Frame::new(64, 32, ChromaFormat::Yuv444, 12, true).unwrap();
        let original = Pixels::ProRes(Ok(frame.clone()));
        let equal = |other| ProResComparison { deep: true, skip: 0 }.equal(&original, &Pixels::ProRes(Ok(other)));
        assert!(equal(frame.clone()));
        for plane in 0..4 {
            let mut one = frame.clone();
            let samples = match plane {
                0 => &mut one.y,
                1 => &mut one.cb,
                2 => &mut one.cr,
                _ => one.alpha.as_mut().unwrap(),
            };
            samples[1903] ^= 1;
            assert!(!equal(one));
        }
        let mut changed = frame.clone();
        changed.color.matrix ^= 1;
        assert!(!equal(changed));
        let mut changed = frame;
        changed.alpha = None;
        assert!(!equal(changed));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn deep_prores_holds_cross_batches_and_match_fresh_packets() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Counted<'a>(ProRes, &'a AtomicUsize);
        impl VideoEncoder for Counted<'_> {
            fn sample_entry(&self) -> SampleEntry {
                self.0.sample_entry()
            }
            fn input(&self, depth: BitDepth) -> Input {
                self.0.input(depth)
            }
            fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
                self.1.fetch_add(1, Ordering::Relaxed);
                self.0.encode(pixels, index)
            }
            fn flush(&mut self) -> Result<Vec<Packet>> {
                self.0.flush()
            }
        }

        for (profile, depth, threads) in [(ProResProfile::Standard, BitDepth::Bpc16, 1), (ProResProfile::P4444Xq, BitDepth::Bpc32, 3)] {
            let full = profile.is_4444();
            let channels = if full { Channels::Rgba } else { Channels::Rgb };
            let make = || ProRes::new(64, 32, profile, channels, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
            let frame = Frame::new(64, 32, make().chroma(), if full { 12 } else { 10 }, full).unwrap();
            let frames: Vec<_> = (0..13)
                .map(|i| {
                    let mut input = frame.clone();
                    if i == 12 {
                        if let Some(a) = input.alpha.as_mut() {
                            a[1903] ^= 1;
                        } else {
                            input.cr[950] ^= 1;
                        }
                    }
                    Arc::new(Pixels::ProRes(Ok(input)))
                })
                .collect();
            let mut reference = make();
            let expected: Vec<_> = frames.iter().enumerate().map(|(i, p)| reference.encode(p, i as u64).unwrap().remove(0)).collect();
            let calls = AtomicUsize::new(0);
            let mut encoders: Vec<Box<dyn VideoEncoder + '_>> = vec![Box::new(Counted(make(), &calls))];
            let mut repeats = Repeats::new(OutputFormat::ProRes, depth, true, threads);
            let mut actual = Vec::new();
            // Each batch has a live renderer tail, but no two inputs share an Arc.
            for range in [0..1, 1..11, 11..13] {
                let mut batch = frames[range.clone()].to_vec();
                repeats
                    .encode(
                        &mut encoders,
                        &mut batch,
                        range.start as u64,
                        None,
                        |_| {},
                        |run| {
                            actual.extend(run.samples().flatten().cloned());
                            Ok(())
                        },
                    )
                    .unwrap();
            }
            // One serial submission for the hold and one for the low-bit change.
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert_eq!(actual.len(), expected.len());
            for (a, b) in actual.iter().zip(expected) {
                assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto));
            }
        }
    }

    #[test]
    fn scattered_changes_pause_full_comparisons_then_allow_holds_again() {
        let mut compare = ProResComparison::default();
        let mut bytes = vec![0; 2048];
        let original = Pixels::Rgba(bytes.clone());
        bytes[1903] = 1;
        assert!(!compare.equal(&original, &Pixels::Rgba(bytes)));
        assert!(!compare.equal(&original, &original));
        assert!((0..32).any(|_| compare.equal(&original, &original)));
    }

    #[test]
    fn mov_batch_holds_to_the_cpu_cap_across_windows() {
        let mut frames: Vec<_> = (0..7).map(|_| Pixels::Rgba(vec![0; 4])).collect();
        // A window's frames go to the first encoders, one each: none past the cap is used.
        for (cap, used) in [(None, 3), (Some(8), 3), (Some(2), 2), (Some(1), 1)] {
            let mut encoders: Vec<Box<dyn VideoEncoder>> = (0..3).map(|id| Box::new(Numbered(id)) as _).collect();
            let mut got = Vec::new();
            encode_batch(
                &mut encoders,
                &mut frames,
                |v, px, k| v.encode(px, 10 + k as u64),
                cap,
                |_| {},
                |_, ps| {
                    got.extend(ps.into_iter().map(|p| (p.data[0], p.data[1])));
                    Ok(())
                },
            )
            .unwrap();
            let expected: Vec<(u8, u8)> = (0..7).map(|k| (k % used, 10 + k)).collect();
            assert_eq!(got, expected, "cap {cap:?}");
        }
    }

    #[test]
    fn parallel_encodes_take_turns_with_renders_under_a_cpu_cap() {
        // Under a cap too small for both sides, a batch's frames take turns: one encodes at a
        // time, beside the render.
        // No cap, or one that holds a whole render batch plus a whole window: windows stay whole.
        for (workers, batch, cap) in [(4, 16, None), (4, 16, Some(20)), (2, 4, Some(8))] {
            assert_eq!(window_cap(workers, batch, cap), None, "{workers} encoders, batch {batch}, cap {cap:?}");
        }
        for (workers, batch, cap) in [(4, 16, 1), (4, 16, 2), (4, 16, 19), (2, 4, 5)] {
            assert_eq!(window_cap(workers, batch, Some(cap)), Some(1), "{workers} encoders, batch {batch}, cap {cap}");
        }
    }

    /// The conversion as first written (per-pixel division and `f32::round`).
    fn yuv420_reference(rgba: &[u8], w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (mut y, mut u, mut v) = (vec![0u8; w * h], vec![0u8; cw * ch], vec![0u8; cw * ch]);
        for cy in 0..ch {
            let mut acc = vec![(0f32, 0f32, 0f32); cw];
            for row in cy * 2..(cy * 2 + 2).min(h) {
                for x in 0..w {
                    let s = &rgba[(row * w + x) * 4..];
                    let (r, g, b) = (s[0] as f32 / 255.0, s[1] as f32 / 255.0, s[2] as f32 / 255.0);
                    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    y[row * w + x] = (16.0 + 219.0 * l).round().clamp(1.0, 254.0) as u8;
                    let a = &mut acc[x / 2];
                    a.0 += (b - l) / 1.8556;
                    a.1 += (r - l) / 1.5748;
                    a.2 += 1.0;
                }
            }
            for (cx, a) in acc.iter().enumerate() {
                u[cy * cw + cx] = (128.0 + 224.0 * a.0 / a.2).round().clamp(1.0, 254.0) as u8;
                v[cy * cw + cx] = (128.0 + 224.0 * a.1 / a.2).round().clamp(1.0, 254.0) as u8;
            }
        }
        (y, u, v)
    }

    #[test]
    fn prores_samples_match_round_at_every_half_step_and_its_neighbours() {
        for n in 1..1024 {
            let half = n as f32 + 0.5;
            for code in [half.next_down(), half, half.next_up()] {
                assert_eq!(prores_sample(code), code.round().clamp(4.0, 1019.0) as u16, "{code}");
            }
        }
    }

    #[test]
    fn prores_alpha_comes_from_the_pixel_it_belongs_to() {
        let (w, h) = (37u32, 17u32);
        let prores = ProRes::new(w, h, ProResProfile::P4444, Channels::Rgba, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, 0, (i / w) as u8, (i * 3) as u8]).collect();
        let alpha = prores.pack_rgba8(&pixels, false).unwrap().alpha.unwrap();
        assert!(alpha.iter().copied().eq(pixels.as_chunks::<4>().0.iter().map(|p| (f32::from(p[3]) * 1023.0 / 255.0).round() as u16)));
    }

    #[test]
    fn prores_verified_rows_keep_an_alpha_only_change_in_the_last_partial_block() {
        let (w, h) = (257u32, 11u32);
        let make = |channels| ProRes::new(w, h, ProResProfile::P4444Xq, channels, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
        let row: Vec<u8> = (0..w).flat_map(|x| [x as u8, 87, 39, x as u8]).collect();
        let mut pixels = row.repeat(h as usize);
        let rgba = make(Channels::Rgba);
        for change in [false, true] {
            if change {
                pixels[6 * row.len() - 1] ^= 1;
            }
            let mut reference = make(Channels::Rgb).pack_rgba8(&pixels, false).unwrap();
            reference.alpha = Some(pixels.as_chunks::<4>().0.iter().map(|p| (f32::from(p[3]) * 1023.0 / 255.0).round() as u16).collect());
            assert_eq!(rgba.pack_rgba8(&pixels, false).unwrap(), reference);
            assert_eq!(rgba.pack_rgba8(&pixels, true).unwrap(), reference);
        }
    }

    #[test]
    fn prores_planes_match_the_reference() {
        for (w, h, full) in [(1usize, 1usize, false), (17, 3, false), (64, 9, false), (50, 9, false), (37, 5, true), (512, 64, true)] {
            let mut seed = (w * 31 + h) as u32;
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            };
            let rgba: Vec<u8> = (0..w * h * 4).map(|_| next()).collect();
            let cw = if full { w } else { w.div_ceil(2) };
            let (mut y, mut cb, mut cr) = (vec![0u16; w * h], vec![0u16; cw * h], vec![0u16; cw * h]);
            rgba_to_yuv_10(&rgba, (w, h), full, &mut y, &mut cb, &mut cr, None);
            let at = |x: usize, row: usize| {
                let s = &rgba[(row * w + x) * 4..];
                let (r, g, b) = (s[0] as f32 / 255.0, s[1] as f32 / 255.0, s[2] as f32 / 255.0);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                (l, (b - l) / 1.8556, (r - l) / 1.5748)
            };
            let code = |v: f32| v.round().clamp(4.0, 1019.0) as u16;
            for row in 0..h {
                for x in 0..w {
                    assert_eq!(y[row * w + x], code(64.0 + 876.0 * at(x, row).0), "{w}x{h} luma {x},{row}");
                }
                for x in 0..cw {
                    let (a, b) = if full { (at(x, row), at(x, row)) } else { (at(x * 2, row), at((x * 2 + 1).min(w - 1), row)) };
                    let got = (cb[row * cw + x], cr[row * cw + x]);
                    assert_eq!(got, (code(512.0 + 896.0 * ((a.1 + b.1) * 0.5)), code(512.0 + 896.0 * ((a.2 + b.2) * 0.5))), "{w}x{h} chroma {x},{row}");
                }
            }
        }
    }

    #[test]
    fn round_pos_is_round() {
        for i in 0..2_000_000u32 {
            let v = i as f32 * 0.000_25;
            assert_eq!(round_pos(v).to_bits(), v.round().to_bits(), "{v}");
            let n = f32::from_bits(v.to_bits().wrapping_sub(1)).max(0.0);
            assert_eq!(round_pos(n).to_bits(), n.round().to_bits(), "{n}");
        }
        for k in 0..1024u32 {
            for v in [k as f32 + 0.5, f32::from_bits((k as f32 + 0.5).to_bits() - 1), f32::from_bits((k as f32 + 0.5).to_bits() + 1)] {
                assert_eq!(round_pos(v), v.round(), "{v}");
            }
        }
        for (i, u) in UNIT8.iter().enumerate() {
            assert_eq!(u.to_bits(), (i as f32 / 255.0).to_bits());
        }
    }

    #[test]
    fn yuv420_matches_the_reference() {
        // Every 8-bit level in every channel, odd sizes, and pseudo-random pixels.
        for (w, h) in [(1, 1), (1, 9), (2, 2), (3, 5), (17, 9), (64, 33), (512, 256)] {
            let mut rgba = vec![0u8; w * h * 4];
            let mut seed = (w * 31 + h) as u32;
            for (i, b) in rgba.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = if i % 7 == 0 { (i / 4 % 256) as u8 } else { (seed >> 24) as u8 };
            }
            let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
            rgba_to_yuv420(&rgba, w, h, &mut y, &mut u, &mut v);
            assert_eq!((y, u, v), yuv420_reference(&rgba, w, h), "{w}x{h}");
        }
        // A seeded search found this cell where summing the bottom row first
        // changes Cb from 169.5 to just below the rounding boundary.
        let tie = [182, 111, 196, 255, 157, 35, 177, 255, 88, 80, 243, 255, 215, 23, 101, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&tie, 2, 2, &mut y, &mut u, &mut v);
        assert_eq!((y, u, v), yuv420_reference(&tie, 2, 2));

        let grey: Vec<u8> = (0..=255u8).flat_map(|g| [g, g, g, 255, g, 255 - g, g / 2, 255]).collect();
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&grey, 512, 1, &mut y, &mut u, &mut v);
        assert_eq!((y, u, v), yuv420_reference(&grey, 512, 1));
    }

    #[test]
    fn planar_movie_input_matches_staged_rgb_across_runs_and_depth_overrides() {
        use effectcraft_project::render_queue::{ColorDepth, RenderSettings};
        use effectcraft_project::{ItemId, Project};

        // Two complete runs and a final cell. Dither must not restart at a run boundary.
        let mut comp = Comp::new(258, 6, FrameRate::new(25, 1), Tick::from_seconds_f64(1.0));
        comp.background = [0.35, 0.02, 0.85];
        let mut img = effectcraft_raster::Image::new(comp.width, comp.height);
        for (i, pixel) in img.data.iter_mut().enumerate() {
            let a = (i % 19) as f32 / 18.0;
            let v = (i % 127) as f32 / 126.0;
            *pixel = [v * a, (1.0 - v) * a, 1.3 * v * a, a];
        }
        // A half-code in eight-bit luma exposes premature rounding in ten-bit output.
        img.data[0] = [166.0 / 255.0, 168.0 / 255.0, 0.0, 1.0];
        // A chroma cell sensitive to addition order in the final run.
        for (i, rgb) in [(256, [182, 111, 196]), (257, [157, 35, 177]), (514, [88, 80, 243]), (515, [215, 23, 101])] {
            let [r, g, b] = rgb.map(|x| x as f32 / 255.0);
            img.data[i] = [r, g, b, 1.0];
        }
        let project = Project::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        for (color_depth, codes) in
            [(ColorDepth::Bpc8, Codes420::Eight), (ColorDepth::Bpc8, Codes420::Ten), (ColorDepth::Bpc16, Codes420::Eight), (ColorDepth::Bpc32, Codes420::Eight)]
        {
            let settings = RenderSettings { color_depth, ..Default::default() };
            let job = crate::Job {
                project: &project,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp: ItemId(0),
                settings: &settings,
                output: &output,
                path: "/a/movie.mp4",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let to = Yuv420::from(codes);
            for (channels, w, h) in [
                (Channels::Rgb, 258, 6),
                (Channels::Rgb, 256, 8),
                (Channels::Rgb, 257, 5),
                (Channels::Rgb, 260, 7),
                (Channels::Rgb, 1, 1),
                (Channels::Alpha, 258, 6),
                (Channels::Alpha, 257, 7),
            ] {
                let rgba = cx.pixels(&img, &comp, channels, w, h);
                let Pixels::Yuv420(mode, frame) = Input::Yuv420(to).pack(&cx, &comp, &img, channels, w, h) else { panic!("expected planes") };
                assert_eq!(mode, to);
                assert_eq!(frame, to.convert(&rgba, w as usize, h as usize), "{color_depth:?} {codes:?} {channels:?} {w}x{h}");
            }
        }
    }

    #[test]
    fn movie_patches_match_full_conversion_across_strides_and_clipped_cells() {
        use crate::pipeline::Picture;

        // The interior rectangle spans a block and a tail on an odd-stride canvas.
        let (w, h) = (25usize, 11usize);
        let original: Vec<u8> = (0..w * h * 4).map(|i| (i * 73 + i / 7) as u8).collect();
        for (x0, y0, x1, y1) in [(4, 2, 22, 8), (0, 0, 2, 2), (20, 2, 25, 6), (2, 8, 8, 11), (24, 10, 25, 11)] {
            let rect = PxRect { x0, y0, x1, y1 };
            let mut whole = original.clone();
            let mut part = Vec::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y as usize * w + x as usize) * 4;
                    let pixel = [(x * 11) as u8, (y * 31) as u8, (x + 7 * y) as u8, (i * 3) as u8];
                    whole[i..i + 4].copy_from_slice(&pixel);
                    part.extend_from_slice(&pixel);
                }
            }
            for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
                let to = Yuv420::from(codes);
                let before = to.convert(&original, w, h);
                let expected = to.convert(&whole, w, h);
                if let (Codes420::Eight, Frame420::Bits8(old)) = (codes, &before) {
                    let direct = patch_420_8(old, &part, rect, w as u32);
                    if x1.is_multiple_of(2) && y1.is_multiple_of(2) {
                        assert_eq!(Frame420::Bits8(direct.unwrap()), expected);
                    } else {
                        assert!(direct.is_none());
                    }
                }
                let picture = Pixels::Yuv420(to, before);
                let Some(Pixels::Yuv420(mode, patched)) = picture.patched(&part, rect, w as u32) else { panic!("missing patch") };
                assert_eq!(mode, to);
                assert_eq!(patched, expected, "{codes:?} {rect:?}");
            }
        }
    }

    #[test]
    fn direct_ten_bit_packing_matches_byte_input_at_exact_byte_colours() {
        use effectcraft_project::render_queue::AlphaMode;
        // All four kinds of 4:2:0 cell (full, right, bottom, corner) have
        // different colours. 4:2:2 also has an unpaired pixel in every row.
        let mut img = effectcraft_raster::Image::new(3, 3);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [(i * 27) as f32 / 255.0, (i % 2) as f32, (i * 11) as f32 / 255.0, 1.0];
        }
        let src = crate::deep::Source { img: &img, channels: Channels::Rgb, mode: AlphaMode::Straight, bg: [0.0; 3] };
        let rgba = img.to_rgba8_over_dithered(src.bg);
        let (mut y, mut u, mut v) = (vec![0; 9], vec![0; 6], vec![0; 6]);
        rgba_to_yuv_10(&rgba, (3, 3), false, &mut y, &mut u, &mut v, None);
        let frame = src.prores(3, 3, ChromaFormat::Yuv422).unwrap();
        assert_eq!((&frame.y, &frame.cb, &frame.cr), (&y, &u, &v));

        effectcraft_raster::yuv::rgba_to_yuv420_bits(&rgba, 3, 3, 10, &mut y, &mut u, &mut v);
        let (mut luma, mut cb, mut cr) = ([0; 9], [0; 4], [0; 4]);
        src.pack::<2, 2>(3, &mut luma, &mut cb, &mut cr);
        assert_eq!((luma.as_slice(), cb.as_slice(), cr.as_slice()), (y.as_slice(), u.as_slice(), v.as_slice()));
    }

    #[test]
    fn yuv_of_primaries() {
        let rgba = [255u8, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420(&rgba, 2, 2, &mut y, &mut u, &mut v);
        assert_eq!(y[0], 235);
        assert_eq!(y[1], 16);
        assert_eq!((u.len(), v.len()), (1, 1));
        let (mut y10, mut cb, mut cr) = (vec![0u16; 4], vec![0u16; 4], vec![0u16; 4]);
        rgba_to_yuv_10(&rgba, (2, 2), true, &mut y10, &mut cb, &mut cr, None);
        assert_eq!(y10[0], 940);
        assert_eq!(y10[1], 64);
        assert_eq!(cb[0], 512);
        assert!(cr[2] > 900, "red has high Cr: {}", cr[2]);
    }

    /// A destination that takes the movie's header, then is slow on every write once `slow` is
    /// set, and refuses the write after the delay when `fails` is set too.
    struct SlowDestination {
        data: std::io::Cursor<Vec<u8>>,
        slow: std::rc::Rc<std::cell::Cell<bool>>,
        fails: bool,
        delay: std::time::Duration,
    }

    impl Write for SlowDestination {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.slow.get() {
                std::thread::sleep(self.delay);
                if self.fails {
                    return Err(std::io::Error::other("destination refused the write"));
                }
            }
            self.data.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl std::io::Seek for SlowDestination {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.data.seek(pos)
        }
    }

    /// #3724 review: muxing an audio sample counts as writing, not as audio (mixing and
    /// encoding), also when the destination refuses it.
    #[test]
    fn an_audio_mux_write_counts_as_writing() {
        use effectcraft_project::render_queue::{OutputModule, RenderSettings};
        let (project, settings, output) = (effectcraft_project::Project::default(), RenderSettings::default(), OutputModule::for_format(OutputFormat::ProRes));
        let job = crate::Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/a/movie.mov",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let delay = std::time::Duration::from_millis(50);
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: 48_000.0 };

        for fails in [false, true] {
            let cx = Cx::new(&job);
            let slow = std::rc::Rc::new(std::cell::Cell::new(false));
            let destination = SlowDestination { data: Default::default(), slow: slow.clone(), fails, delay };
            let mut mux = Mp4Writer::new(destination, WriterOptions::new(Brand::Mov)).expect("movie header");
            let track = mux.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48_000)).expect("audio track");
            slow.set(true);
            let started = Instant::now();
            let result = audio_step(&cx, &mut mux, track, None, || Ok(vec![(vec![0; 4], 1)]));
            let wall = started.elapsed().as_secs_f64();

            assert_eq!(result.is_err(), fails, "the refused write is passed on");
            let timing = cx.timing(wall, 0);
            let write = timing.write_seconds.expect("the attempted mux write is timed as writing");
            let audio = timing.audio_seconds.expect("mixing and encoding are timed as audio");
            assert!(write >= delay.as_secs_f64(), "fails {fails}: the slow write is in writing: {timing:?}");
            assert!(audio + write <= wall, "fails {fails}: the write counts once, not in audio too: {timing:?}");
        }
    }
}
