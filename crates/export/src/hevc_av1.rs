//! HEVC (`craft_video::hevc`) and AV1 (`craft_video::av1`) video encoders for the MP4
//! movie writer (`hvc1` / `av01` sample entries) and AV1 in WebM, configured from the Output
//! Module's [`VideoCodecOptions`].

mod changes;
mod hold;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod ladder;
mod recurrent;
mod static_group;
mod still;

use changes::Changes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use craft_media::isobmff::{Av1Config, CodecConfig, FourCc, HevcConfig, SampleEntry};
use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{CodecProfile, OutputModule, RateControlMode, VideoCodecOptions};
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use effectcraft_time::FrameRate;

use crate::encode::priors::{Priors, Region};
use crate::encode::{Codes, Input, Packet, Pixels, ReplayCodec, VideoEncoder};
use crate::{ExportError, Result};

fn enc_err(e: impl std::fmt::Display) -> ExportError {
    ExportError::Encode(e.to_string())
}

/// The planes an encoder of `bits` (8 or 10) takes its frames as.
fn planes_of(bits: u8) -> Yuv420 {
    if bits > 8 { Codes420::Ten.into() } else { Codes420::Eight.into() }
}

/// Scratch belongs to one fixed-size, fixed-depth encoder. A weak handle
/// prevents address recycling while letting the last strong owner drop all
/// sample storage. An ordinary write invalidates the binding before reuse.
#[derive(Default)]
struct Words {
    buf: Planes<u16>,
    source: Option<still::Source>,
}

impl Words {
    fn prepare<'a>(&'a mut self, frame: &'a Frame420, shared: Option<&Arc<Frame420>>) -> &'a Planes<u16> {
        let f = match frame {
            Frame420::Bits8(f) => f,
            Frame420::Bits10(deep) => return deep,
        };
        let shared = shared.filter(|p| std::ptr::eq(p.as_ref(), frame));
        if let (Some(still::Source::Packed(last)), Some(now)) = (&self.source, shared)
            && last.as_ptr() == Arc::as_ptr(now)
        {
            log::debug!(target: "effectcraft_export", "verified held 4:2:0 input, reused widened planes");
            return &self.buf;
        }
        self.widen(f, shared.map(|p| still::Source::Packed(Arc::downgrade(p))))
    }

    fn prepare_still<'a>(&'a mut self, frame: &'a Frame420, owner: Option<still::Source>) -> &'a Planes<u16> {
        let f = match frame {
            Frame420::Bits8(f) => f,
            Frame420::Bits10(deep) => return deep,
        };
        if self.source.as_ref().zip(owner.as_ref()).is_some_and(|(last, now)| last.same(now)) {
            log::debug!(target: "effectcraft_export", "HEVC still prior reused bound input");
            return &self.buf;
        }
        // Rebind a fresh allocation only after comparing every widened sample.
        if recurrent::same_main(frame, &self.buf) {
            self.source = owner;
            log::debug!(target: "effectcraft_export", "HEVC still prior matched all widened input samples");
            return &self.buf;
        }
        log::debug!(target: "effectcraft_export", "HEVC still prior declined=input-mismatch");
        self.widen(f, owner)
    }

    fn widen(&mut self, f: &Planes<u8>, owner: Option<still::Source>) -> &Planes<u16> {
        self.source = owner;
        let buf = &mut self.buf;
        for (to, from) in [(&mut buf.y, &f.y), (&mut buf.u, &f.u), (&mut buf.v, &f.v)] {
            to.clear();
            to.extend(from.iter().map(|&c| u16::from(c)));
        }
        buf
    }
}

type StockResult = std::result::Result<(Vec<u8>, bool, Option<usize>), String>;

/// The pinned encoder has no hint API. When the optional wavefront delta
/// is linked, Rust prefers its inherent method for nonempty proposals. Use
/// the ordinary entry point explicitly for empty input and cache catch-up.
trait StockHevc {
    const RENDER_HINTS: bool = false;

    fn encode_with_render_hints(&mut self, frame: &craft_video::hevc::Frame<'_>, regions: &[Region]) -> StockResult;
}

impl StockHevc for craft_video::hevc::Encoder {
    fn encode_with_render_hints(&mut self, frame: &craft_video::hevc::Frame<'_>, _: &[Region]) -> StockResult {
        self.encode(frame).map(|p| (p.data, p.keyframe, None)).map_err(|e| e.to_string())
    }
}

/// The optional codec advertises the same capability alongside its inherent
/// encode method. Never build a per-picture search plane for the stock pin.
pub(crate) fn render_hints_available() -> bool {
    craft_video::hevc::Encoder::RENDER_HINTS
}

fn encode_hevc(p: &Planes<u16>, enc: &mut craft_video::hevc::Encoder, w: usize, regions: &[Region]) -> Result<Packet> {
    let frame = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: w.div_ceil(2) };
    let (data, key, hits) = if regions.is_empty() {
        StockHevc::encode_with_render_hints(enc, &frame, regions).map_err(ExportError::Encode)?
    } else {
        enc.encode_with_render_hints(&frame, regions).map_err(enc_err)?
    };
    if !regions.is_empty() {
        match hits {
            Some(n) => log::debug!(target: "effectcraft_export", "HEVC prior regions={} verified_searches={n} qp=unchanged", regions.len()),
            None => log::debug!(target: "effectcraft_export", "HEVC prior declined=unsupported-or-invalid qp=unchanged"),
        }
    }
    Ok(Packet { data, key, cto: 0 })
}

/// The same planes are compared, encoded and (only after admission) retained.
/// Temporary encoder scratch and byte-derived frames still require a copy.
enum HevcPlanes<'a> {
    Borrowed(&'a Planes<u16>),
    Shared(&'a Arc<Planes<u16>>),
}

impl HevcPlanes<'_> {
    fn planes(&self) -> &Planes<u16> {
        match self {
            Self::Borrowed(p) => p,
            Self::Shared(p) => p,
        }
    }

    fn retain(self) -> Arc<Planes<u16>> {
        match self {
            Self::Borrowed(p) => Arc::new(p.clone()),
            Self::Shared(p) => Arc::clone(p),
        }
    }
}

struct CachedFrame {
    // Bound only after encoding or exact comparison against this slot.
    source: Option<still::Source>,
    probe: recurrent::Probe,
    // Either the complete input or the first picture that changes refer to.
    input: Arc<Planes<u16>>,
    changes: Option<Arc<Changes>>,
    packet: Packet,
    // Cumulative payload and any reconstruction scratch reservation, so truncating to a matching prefix also restores the budget.
    bytes: usize,
}

impl CachedFrame {
    fn bound_to(&self, source: &still::Source) -> bool {
        self.source.as_ref().is_some_and(|s| s.same(source))
    }

    // A patch is part of the identity. Different pictures often use the
    // same base. Sharing the base alone cannot prove equality.
    fn same_picture(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.input, &other.input)
            && match (&self.changes, &other.changes) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    fn matches(&self, p: &Planes<u16>) -> bool {
        match &self.changes {
            Some(changes) => changes.matches(&self.input, p),
            None => self.input.as_ref() == p,
        }
    }

    fn matches_probe(&self, p: &Planes<u16>, probe: recurrent::Probe) -> bool {
        self.probe == probe && self.changes.as_ref().is_none_or(|delta| delta.possible(p)) && self.matches(p)
    }

    fn reconstruct<'a, 's>(&'a self, scratch: &'s mut changes::Scratch<'a>) -> &'s Planes<u16> {
        match &self.changes {
            Some(changes) => scratch.picture(&self.input, changes),
            None => &self.input,
        }
    }
}

/// Exact comparison against the last complete input during capture. Local
/// to one submission so a miss can never survive a rotation or prefix repair.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Predecessor {
    Unchecked,
    Equal,
    Different,
}

/// Just the preceding complete GOP, replaced in place on a miss. All settings and the
/// sample entry are fixed for this encoder's lifetime.
struct GopCache {
    frames: Vec<CachedFrame>,
    interval: u64,
    end: u64,
    misses: u8,
}

impl GopCache {
    const MAX_BYTES: usize = 96 * 1024 * 1024;

    fn new(cfg: &craft_video::hevc::EncoderConfig, total: u64) -> Option<Self> {
        let interval = u64::from(cfg.keyint);
        // Bound both metadata and the number of frames to catch up on a late miss.
        if cfg!(target_arch = "wasm32")
            || !matches!(cfg.rate, craft_video::hevc::RateControl::ConstantQp(_))
            || !(1..=120).contains(&interval)
            || total < interval * 2
            || total > i64::MAX as u64
            // Even-sized 4:2:0 planes of u16 samples use three bytes per pixel.
            || u64::from(cfg.width) * u64::from(cfg.height) > Self::MAX_BYTES as u64 / 3
        {
            return None;
        }
        Some(Self { frames: Vec::new(), interval, end: total - total % interval, misses: 0 })
    }

    fn hit(&mut self, pos: usize, source: Option<still::Source>) -> Packet {
        if pos + 1 == self.frames.len() {
            self.misses = 0;
        }
        if source.is_some() {
            self.frames[pos].source = source;
        }
        self.frames[pos].packet.clone()
    }

    // A freshly verified owner can also prove another slot referring to
    // exactly the same retained picture. Emit the requested slot's own
    // packet, even when the owner recurs after intervening motion.
    fn known_hit(&mut self, index: u64, source: &still::Source) -> Option<Packet> {
        if self.frames.len() != self.interval as usize {
            return None;
        }
        let pos = (index % self.interval) as usize;
        let slot = &self.frames[pos];
        if slot.bound_to(source) {
            Some(self.hit(pos, None))
        } else if self.frames.iter().any(|f| f.bound_to(source) && f.same_picture(slot)) {
            Some(self.hit(pos, Some(source.clone())))
        } else {
            None
        }
    }

    /// Only while filling this group is the last slot the lane predecessor.
    /// A complete group belongs to a different interval. A patch base alone
    /// does not describe its slot.
    fn last_full(&self) -> Option<&CachedFrame> {
        let last = self.frames.last()?;
        (self.frames.len() < self.interval as usize && last.changes.is_none()).then_some(last)
    }

    fn remember(&mut self, picture: HevcPlanes<'_>, packet: &Packet, budget: usize, source: Option<still::Source>, prior: Predecessor) -> bool {
        if packet.key != self.frames.is_empty() {
            return false;
        }
        let p = picture.planes();
        let last = self.frames.last();
        let mut bytes = last.map_or(0, |f| f.bytes).saturating_add(packet.data.len());
        let Some(available) = budget.checked_sub(bytes) else { return false };
        let full = (p.y.len() + p.u.len() + p.v.len()) * size_of::<u16>();
        // Reserve a single reusable catch-up picture with the first patch.
        let reserve = if self.frames.iter().any(|f| f.changes.is_some()) { 0 } else { full };
        let tight = full > budget / self.interval as usize;
        // An incoming picture can already be the last complete retained
        // allocation, including after a successful byte-to-word comparison.
        // Sharing a patch base never identifies its reconstructed input.
        let bound = last
            .filter(|f| f.changes.is_none() && std::ptr::eq(f.input.as_ref(), p))
            .or_else(|| source.as_ref().and_then(|owner| self.bound_frame(owner)));
        let probe = bound.map_or_else(|| recurrent::Probe::read(p), |f| f.probe);
        // An equal input already borrows the last allocation. On a verified
        // miss, only older pictures can still match this submission.
        let held = bound
            .or_else(|| last.filter(|f| prior == Predecessor::Unchecked && f.matches_probe(p, probe)))
            .or_else(|| if tight { self.recurrent(p, probe) } else { None });
        let (input, changes) = if let Some(held) = held {
            (Arc::clone(&held.input), held.changes.clone())
        } else if let Some(first) = self.frames.first()
            // Avoid scanning small groups that fit already. Give up quickly
            // on dense motion. A full picture may still fit after a hold.
            && tight
            && let Some(room) = available.checked_sub(reserve)
            && let Some(delta) = Changes::between(&first.input, p, room.min(full / 16))
        {
            bytes += reserve + delta.bytes();
            (Arc::clone(&first.input), Some(Arc::new(delta)))
        } else if full <= available {
            bytes += full;
            (picture.retain(), None)
        } else {
            return false;
        };
        self.frames.push(CachedFrame { source, probe, input, changes, packet: packet.clone(), bytes });
        true
    }
}

pub(crate) struct Hevc<'a> {
    enc: craft_video::hevc::Encoder,
    w: u32,
    h: u32,
    bits: u8,
    codes: Codes,
    planes: Words,
    gop: Option<GopCache>,
    still: Option<still::Still>,
    /// Absolute display index of the last fresh submission on this lane.
    previous: Option<u64>,
    /// The job's stop request ([`crate::JobOptions::stop`]).
    stop: Option<&'a AtomicBool>,
}

/// The HEVC encoder settings for an output module.
pub(crate) fn hevc_config(w: u32, h: u32, rate: FrameRate, om: &OutputModule) -> craft_video::hevc::EncoderConfig {
    use craft_video::hevc as he;
    let o: &VideoCodecOptions = &om.codec;
    let mut cfg = he::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.profile = match o.profile {
        CodecProfile::Main => he::Profile::Main,
        CodecProfile::Main10 => he::Profile::Main10,
    };
    cfg.level_idc = o.hevc_level_idc();
    cfg.rate = match o.rate_control {
        RateControlMode::Bitrate => he::RateControl::Bitrate { kbps: om.bitrate_kbps.max(50) },
        RateControlMode::Quality => he::RateControl::ConstantQp(o.hevc_qp()),
    };
    cfg.keyint = om.keyint(rate.as_f64());
    cfg
}

impl<'a> Hevc<'a> {
    pub(crate) fn new(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes, total: u64, stop: Option<&'a AtomicBool>) -> Result<Self> {
        let mut cfg = hevc_config(w, h, rate, om);
        (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (codes.primaries, codes.transfer, codes.matrix);
        let bits = cfg.profile.bit_depth();
        let enc = craft_video::hevc::Encoder::new(cfg).map_err(enc_err)?;
        let gop = GopCache::new(enc.config(), total);
        Ok(Hevc { enc, w, h, bits, codes, planes: Words::default(), gop, still: None, previous: None, stop })
    }

    pub(crate) fn for_job(job: &crate::Cx<'a>, w: u32, h: u32, rate: FrameRate, codes: Codes, end: u64) -> Result<Self> {
        let mut movie = Self::new(w, h, rate, job.output, codes, end, job.job.options.stop)?;
        if !cfg!(target_arch = "wasm32")
            && job.options.kept.is_none()
            && job.options.hardware.is_none()
            && job.output.channels == effectcraft_project::render_queue::Channels::Rgb
            && std::env::var("EFFECTCRAFT_HEVC_STILLS").as_deref() == Ok("1")
        {
            movie.still = still::Still::new(&movie.enc, job.options.cache_budget);
            if movie.still.is_none() {
                log::debug!(target: "effectcraft_export", "HEVC fixed reference replay declined=configuration");
            }
        }
        Ok(movie)
    }

    /// ISO/IEC 14496-15 HEVCDecoderConfigurationRecord. Sample durations
    /// are authoritative here. Leave avgFrameRate and constantFrameRate
    /// unspecified, preserving temporal layers and the NAL length field.
    pub(crate) fn variable_entry(&self) -> Option<SampleEntry> {
        let mut record = self.enc.hvcc();
        if self.enc.config().keyint != 1 || record.first() != Some(&1) {
            return None;
        }
        let [hi, lo, flags] = record.get_mut(19..22)? else { return None };
        *hi = 0;
        *lo = 0;
        *flags &= 0x3f;
        let cfg = HevcConfig::parse(&record).ok()?;
        let mut entry = SampleEntry::hevc(cfg, self.w.try_into().ok()?, self.h.try_into().ok()?);
        crate::encode::tag_nclx_limited(&mut entry, self.codes);
        Some(entry)
    }
}

impl VideoEncoder for Hevc<'_> {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = HevcConfig::parse(&self.enc.hvcc()).unwrap_or_default();
        let mut entry = SampleEntry::hevc(cfg, self.w as u16, self.h as u16);
        crate::encode::tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if self.bits == 10 && depth != BitDepth::Bpc8 { Input::Main10 { share_with_gop: self.gop.is_some() } } else { Input::Yuv420(planes_of(self.bits)) }
    }
    fn replay_codec(&self, keyint: u32, depth: BitDepth) -> Option<ReplayCodec> {
        let cfg = self.enc.config();
        // The exact pose proof covers the byte renderer. Main10 widens
        // those same colours deterministically. A deep render instead
        // converts float pixels directly and needs its own proof.
        let covered = self.bits == 8 || (self.bits == 10 && depth == BitDepth::Bpc8);
        (covered && cfg.keyint == keyint && matches!(cfg.rate, craft_video::hevc::RateControl::ConstantQp(_))).then_some(ReplayCodec::Hevc)
    }
    fn shorten_unstarted(&mut self, end: u64) -> bool {
        // Only the optional picture cache depends on the movie length.
        // Resolve it before selecting Main10 shared input for this run.
        self.gop = GopCache::new(self.enc.config(), end);
        true
    }
    fn single_gop(&mut self, keyint: u64) {
        // The cache interval comes from the effective encoder configuration.
        if self.gop.as_ref().is_some_and(|cache| cache.interval == keyint) {
            self.gop = None;
        }
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        self.encode_with_priors(pixels, index, None)
    }
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        self.picture(pixels, index, hints, None)
    }
    fn encode_shared(&mut self, pixels: &Arc<Pixels>, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        self.picture(pixels, index, hints, Some(pixels))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

impl Hevc<'_> {
    fn picture(&mut self, pixels: &Pixels, index: u64, hints: Option<&Priors>, serial: Option<&Arc<Pixels>>) -> Result<Vec<Packet>> {
        // A whole-group cache hit leaves a gap in this lane. A fixed-point
        // replay instead preserves the live filtered reference for the next P.
        let previous = self.previous.take();
        if self.gop.as_ref().is_some_and(|gop| index >= gop.end) {
            self.gop = None;
        }
        let source = if self.still.is_some() || self.gop.is_some() { still::Source::new(pixels, serial) } else { None };
        if let (Some(gop), Some(owner)) = (&mut self.gop, &source)
            && let Some(packet) = gop.known_hit(index, owner)
        {
            return Ok(vec![packet]);
        }
        let adjacent = previous.and_then(|i| i.checked_add(1)) == Some(index);
        if adjacent
            && self.gop.is_none()
            && let Some(still) = &mut self.still
            && let Some(packet) = still.replay(source.as_ref(), index, self.enc.config().keyint)?
        {
            self.previous = Some(index);
            return Ok(vec![packet]);
        }
        // While filling a group, an unchanged owner can borrow its already
        // widened full picture. A delta's base is never the ready picture.
        let retained = self.gop.as_ref().and_then(|gop| {
            if gop.frames.len() == gop.interval as usize {
                return None;
            }
            let known = gop.bound_frame(source.as_ref()?)?;
            known.changes.is_none().then(|| Arc::clone(&known.input))
        });
        let frame;
        let matched;
        let mut prior = Predecessor::Unchecked;
        let picture = match (pixels, &retained) {
            (_, Some(p)) => HevcPlanes::Shared(p),
            (Pixels::Hevc10(p), _) if self.bits == 10 => HevcPlanes::Shared(p),
            _ => {
                frame = pixels.planes(self.bits, self.w, self.h)?;
                let shared = hints.and_then(|h| h.shared(pixels, index, (self.w, self.h)));
                if self.bits == 8
                    && self.gop.is_none()
                    && let Some(still) = &mut self.still
                    && still.repacked(&frame, &self.planes.buf, source.as_ref(), index, self.enc.config().keyint)
                    && adjacent
                {
                    let regions = hints.map_or(&[][..], |h| h.regions((self.w, self.h), index, previous, self.enc.config().keyint));
                    let packet = still.encode(&mut self.enc, &self.planes.buf, regions, source, true)?;
                    self.previous = Some(index);
                    return Ok(vec![packet]);
                }
                // The separate fixed-reference experiment already compared
                // repacked input above. Avoid a second scan on its misses.
                let still_input = self.bits == 8
                    && (self.still.is_none() || self.gop.is_some())
                    && hints.is_some_and(|h| h.still_input && h.follows((self.w, self.h), index, previous, self.enc.config().keyint));
                // During group fill the last full picture is also the input
                // remember() would compare against. Verify it once, even if
                // scratch is older because a retained owner bypassed widening.
                if let Some(last) = self.gop.as_ref().filter(|_| still_input).and_then(GopCache::last_full) {
                    if recurrent::same_main(&frame, &last.input) {
                        prior = Predecessor::Equal;
                        matched = Arc::clone(&last.input);
                        log::debug!(target: "effectcraft_export", "HEVC still prior matched retained input");
                        HevcPlanes::Shared(&matched)
                    } else {
                        // Do not scan stale scratch as well on a miss.
                        prior = Predecessor::Different;
                        HevcPlanes::Borrowed(self.planes.prepare(&frame, shared))
                    }
                } else if still_input {
                    HevcPlanes::Borrowed(self.planes.prepare_still(&frame, still::Source::new(pixels, serial)))
                } else {
                    HevcPlanes::Borrowed(self.planes.prepare(&frame, shared))
                }
            }
        };
        // Main10 arrives as native words. A fresh allocation can qualify
        // for the same fixed-reference probe as a repeated owner. Move
        // retention's exact comparison before encode, never through RGBA.
        let deep_candidate = self.bits == 10
            && self.still.is_some()
            && hints.is_some_and(|h| h.still_input && h.follows((self.w, self.h), index, previous, self.enc.config().keyint))
            && matches!(pixels, Pixels::Hevc10(_) | Pixels::Yuv420(_, Frame420::Bits10(_)) | Pixels::Held420(_))
            && picture.planes().fits(self.w, self.h);
        // A failed lookup can abandon the group below. That repair is
        // never an uncached comparison opportunity on this submission.
        let uncached_deep = deep_candidate && self.gop.is_none();
        let matched_deep;
        let picture = if let Some(last) = self.gop.as_ref().filter(|_| deep_candidate).and_then(GopCache::last_full) {
            let p = picture.planes();
            if std::ptr::eq(last.input.as_ref(), p) || last.matches_probe(p, recurrent::Probe::read(p)) {
                prior = Predecessor::Equal;
                matched_deep = Arc::clone(&last.input);
                HevcPlanes::Shared(&matched_deep)
            } else {
                prior = Predecessor::Different;
                picture
            }
        } else {
            picture
        };
        let p = picture.planes();
        // CQ IDRs reset picture order and references. With no lookahead, an exact
        // prefix can go straight to the mux on its usual schedule. Only a whole GOP
        // may be skipped: on divergence rebuild the prefix in the same encoder.
        if let Some(gop) = &mut self.gop
            && gop.frames.len() == gop.interval as usize
        {
            let pos = (index % gop.interval) as usize;
            if gop.frames[pos].matches_probe(p, recurrent::Probe::read(p)) {
                return Ok(vec![gop.hit(pos, source)]);
            }
            // No progress call can interrupt this catch-up, so it watches the stop request.
            let mut scratch = changes::Scratch::default();
            for f in &gop.frames[..pos] {
                if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                    return Err(ExportError::Cancelled);
                }
                still::submit(self.still.as_mut(), &mut self.enc, f.reconstruct(&mut scratch), &[], None, false)?;
            }
            gop.frames.truncate(pos);
            gop.misses += 1;
            if gop.misses >= 3 {
                self.gop = None;
            }
        }
        let regions = hints.map_or(&[][..], |h| h.regions((self.w, self.h), index, previous, self.enc.config().keyint));
        let still_source = if self.still.is_some() { source.clone() } else { None };
        let packet = if let Some(still) = self.still.as_mut().filter(|_| prior == Predecessor::Equal && p.fits(self.w, self.h)) {
            still.encode(&mut self.enc, p, regions, still_source, true)?
        } else if let Some(still) = self.still.as_mut().filter(|_| uncached_deep) {
            still.deep_candidate(&mut self.enc, p, regions, still_source)?
        } else {
            still::submit(self.still.as_mut(), &mut self.enc, p, regions, still_source, adjacent)?
        };
        self.previous = Some(index);
        if let Some(gop) = &mut self.gop
            && !gop.remember(picture, &packet, GopCache::MAX_BYTES, source, prior)
        {
            self.gop = None;
        }
        Ok(vec![packet])
    }
}

pub(crate) struct Av1<'a> {
    enc: craft_video::av1::Encoder,
    w: u32,
    h: u32,
    bits: u8,
    codes: Codes,
    planes: Words,
    hold: Option<hold::Hold>,
    replay: Option<static_group::Replay<'a>>,
    #[cfg(not(target_arch = "wasm32"))]
    widened_at: Option<u64>,
}

/// The AV1 encoder settings for an output module.
pub(crate) fn av1_config(w: u32, h: u32, rate: FrameRate, om: &OutputModule) -> craft_video::av1::EncoderConfig {
    use craft_video::av1 as ae;
    let o: &VideoCodecOptions = &om.codec;
    let mut cfg = ae::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    cfg.bit_depth = o.profile.bit_depth();
    cfg.level_idx = o.av1_level_idx();
    cfg.rate = match o.rate_control {
        RateControlMode::Bitrate => ae::RateControl::Bitrate { kbps: om.bitrate_kbps.max(50) },
        RateControlMode::Quality => ae::RateControl::ConstantQ(o.av1_qindex()),
    };
    cfg.keyint = om.keyint(rate.as_f64());
    cfg
}

impl<'a> Av1<'a> {
    pub(crate) fn new(w: u32, h: u32, rate: FrameRate, om: &OutputModule, codes: Codes) -> Result<Self> {
        let mut cfg = av1_config(w, h, rate, om);
        (cfg.color_primaries, cfg.transfer_characteristics, cfg.matrix_coefficients) = (codes.primaries, codes.transfer, codes.matrix);
        let bits = cfg.bit_depth;
        let enc = craft_video::av1::Encoder::new(cfg).map_err(enc_err)?;
        Ok(Av1 {
            enc,
            w,
            h,
            bits,
            codes,
            planes: Words::default(),
            hold: None,
            replay: None,
            #[cfg(not(target_arch = "wasm32"))]
            widened_at: None,
        })
    }

    pub(crate) fn for_job(job: &crate::Cx<'a>, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<Self> {
        let mut av1 = Self::new(w, h, rate, job.output, codes)?;
        if let Some(displays) = job.av1_holds() {
            av1.hold = hold::Hold::new(&av1.enc, job.options.cache_budget, Arc::clone(displays));
        } else if !cfg!(target_arch = "wasm32")
            && std::env::var("EFFECTCRAFT_AV1_GROUP_REPLAY").is_ok_and(|v| v == "1")
            && let Some(comp) = job.comp()
        {
            av1.replay = static_group::Replay::new(&av1.enc, job.settings.frame_count(comp), job.options.cache_budget, job.options.stop);
        }
        Ok(av1)
    }
    /// The `av1C` record (also the WebM CodecPrivate).
    pub(crate) fn av1c(&self) -> Vec<u8> {
        self.enc.av1c()
    }
}

impl VideoEncoder for Av1<'_> {
    fn shorten_unstarted(&mut self, _end: u64) -> bool {
        // Replay admission uses length only as a cost heuristic.
        true
    }
    fn single_gop(&mut self, keyint: u64) {
        if u64::from(self.enc.config().keyint) == keyint {
            self.replay = None;
        }
    }
    fn webm_private(&self) -> Option<Vec<u8>> {
        Some(self.av1c())
    }
    fn sample_entry(&self) -> SampleEntry {
        let cfg = Av1Config::parse(&self.enc.av1c()).unwrap_or_default();
        let mut entry = SampleEntry::video(FourCc(*b"av01"), CodecConfig::Av1(cfg), self.w as u16, self.h as u16);
        crate::encode::tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn input(&self, depth: BitDepth) -> Input {
        if self.bits == 10 && depth != BitDepth::Bpc8 { Input::Main10 { share_with_gop: false } } else { Input::Yuv420(planes_of(self.bits)) }
    }
    fn replay_codec(&self, keyint: u32, depth: BitDepth) -> Option<ReplayCodec> {
        // A shown key resets references and entropy state. Bitrate feedback
        // survives a key, and held inter pictures have their own lane clock.
        let cfg = self.enc.config();
        if self.hold.is_some()
            || depth != BitDepth::Bpc8
            || self.bits != 8
            || !self.w.is_multiple_of(2)
            || !self.h.is_multiple_of(2)
            || cfg.keyint != keyint
            || !matches!(cfg.rate, craft_video::av1::RateControl::ConstantQ(_))
        {
            return None;
        }
        Some(ReplayCodec::Av1(self.enc.sequence_header_obu()))
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        self.encode_with_priors(pixels, index, None)
    }
    fn encode_shared(&mut self, pixels: &Arc<Pixels>, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        let packets = self.picture(pixels, index, hints, Some(pixels))?;
        if let Some(hold) = &mut self.hold {
            hold.bind(pixels);
        }
        Ok(packets)
    }
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        self.picture(pixels, index, hints, None)
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

impl Av1<'_> {
    fn picture(&mut self, pixels: &Pixels, index: u64, hints: Option<&Priors>, serial: Option<&Arc<Pixels>>) -> Result<Vec<Packet>> {
        use static_group::Decision;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.widened_at = None;
        }
        let frame = match &mut self.hold {
            Some(hold) => match hold.decide(&mut self.enc, index, pixels, &self.planes.buf)? {
                hold::Decision::Display(packet) => return Ok(vec![packet]),
                hold::Decision::Encode(frame) => frame,
            },
            None => pixels.planes(self.bits, self.w, self.h)?,
        };
        // A late miss must rebuild from the previous input before prepare
        // overwrites the widened eight-bit planes.
        let decision = match &mut self.replay {
            Some(replay) => replay.probe(&mut self.enc, &frame, &mut self.planes, still::Source::new(pixels, serial))?,
            None => Decision::Fresh,
        };
        let w = self.w as usize;
        let p = match decision {
            Decision::Replay(pk) => return Ok(vec![Packet { data: pk.data, key: pk.keyframe, cto: 0 }]),
            Decision::Widened => &self.planes.buf,
            Decision::Fresh => {
                let shared = hints.and_then(|h| h.shared(pixels, index, (self.w, self.h)));
                self.planes.prepare(&frame, shared)
            }
        };
        let input = craft_video::av1::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: w.div_ceil(2) };
        let pk = self.enc.encode(&input).map_err(enc_err)?;
        #[cfg(not(target_arch = "wasm32"))]
        if self.bits == 8 && self.hold.is_none() {
            self.widened_at = Some(index);
        }
        if let Some(hold) = &mut self.hold {
            hold.observe(index, &pk, frame, &mut self.planes.buf, serial);
        } else if let Some(replay) = &mut self.replay {
            replay.observe(&frame, &pk);
        }
        Ok(vec![Packet { data: pk.data, key: pk.keyframe, cto: 0 }])
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_raster::yuv::rgba_to_yuv420_bits;

    use super::*;

    #[test]
    fn av1_replay_requires_the_same_closed_cadence_without_hold_or_rate_history() {
        let make = |width, profile, mode| {
            let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Av1);
            om.codec.profile = profile;
            om.codec.rate_control = mode;
            om.keyframe_interval = 6;
            let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
            Av1::new(width, 32, FrameRate::new(30, 1), &om, codes).unwrap()
        };
        let mut encoder = make(32, CodecProfile::Main, RateControlMode::Quality);
        assert!(encoder.replay_codec(6, BitDepth::Bpc8).is_some());
        assert!(encoder.replay_codec(3, BitDepth::Bpc8).is_none());
        encoder.hold = Some(hold::Hold::new(&encoder.enc, None, Default::default()).unwrap());
        assert!(encoder.replay_codec(6, BitDepth::Bpc8).is_none());
        assert!(make(32, CodecProfile::Main, RateControlMode::Bitrate).replay_codec(6, BitDepth::Bpc8).is_none());
        assert!(make(32, CodecProfile::Main10, RateControlMode::Quality).replay_codec(6, BitDepth::Bpc8).is_none());
        assert!(make(31, CodecProfile::Main, RateControlMode::Quality).replay_codec(6, BitDepth::Bpc8).is_none());
    }

    #[test]
    fn held_words_follow_all_three_planes_and_release_the_input() {
        let plane = |v| Arc::new(Frame420::Bits8(Planes { y: vec![16; 16], u: vec![128; 4], v: vec![v; 4] }));
        let (first, second) = (plane(92), plane(93));
        let mut words = Words::default();
        let expected = words.prepare(&first, Some(&first)).clone();
        assert_eq!(words.prepare(&first, Some(&first)), &expected);
        assert_ne!(words.prepare(&second, Some(&second)), &expected);
        assert_eq!(words.prepare(&first, Some(&first)), &expected);
        assert_ne!(words.prepare(&second, None), &expected);
        assert_eq!(words.prepare(&first, Some(&first)), &expected);
        // A valid but unrelated receipt cannot relabel different bytes.
        assert_ne!(words.prepare(&second, Some(&first)), &expected);
        assert_eq!(words.prepare(&first, Some(&first)), &expected);
        let observer = Arc::downgrade(&first);
        drop(first);
        assert!(observer.upgrade().is_none());
    }

    #[test]
    fn false_still_replaces_the_last_cr_word_and_invalidates_the_old_owner() {
        let picture = |last| {
            let mut planes = Planes { y: vec![16; 18 * 16], u: vec![128; 9 * 8], v: vec![128; 9 * 8] };
            *planes.v.last_mut().unwrap() = last;
            Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(planes)))
        };
        let (a, copy, edit) = (picture(128), picture(128), picture(129));
        let mut words = Words::default();
        for px in [&a, &copy, &copy, &edit, &copy] {
            let frame = px.planes(8, 18, 16).unwrap();
            let actual = words.prepare_still(&frame, still::Source::new(px, Some(px)));
            let mut ordinary = Words::default();
            assert_eq!(actual, ordinary.prepare(&frame, None));
        }
        // An ordinary write between predictions must also retire the binding.
        words.prepare(&edit.planes(8, 18, 16).unwrap(), None);
        let restored = copy.planes(8, 18, 16).unwrap();
        let actual = words.prepare_still(&restored, still::Source::new(&copy, Some(&copy)));
        assert!(hold::same(&restored, actual));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn borrowing_a_patch_base_does_not_repeat_the_patched_picture() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(64, 32, 25, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 6;
        let mut gop = GopCache::new(&cfg, 12).unwrap();
        let budget = 3 * 64 * 32 * 3;
        let base = Arc::new(Planes { y: vec![16; 2048], u: vec![128; 512], v: vec![128; 512] });
        let mut edit = base.as_ref().clone();
        edit.v[17] += 1;
        let mut packet = Packet { data: vec![1], key: true, cto: 0 };
        assert!(gop.remember(HevcPlanes::Shared(&base), &packet, budget, None, Predecessor::Unchecked));
        packet.key = false;
        assert!(gop.remember(HevcPlanes::Borrowed(&edit), &packet, budget, None, Predecessor::Unchecked));
        assert!(gop.frames[1].changes.is_some() && Arc::ptr_eq(&base, &gop.frames[1].input));
        assert!(gop.remember(HevcPlanes::Shared(&base), &packet, budget, None, Predecessor::Unchecked));
        assert!(gop.frames[2].matches(&base));
        assert!(!gop.frames[2].matches(&edit));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn fresh_still_after_a_retained_owner_uses_the_last_picture_and_checks_chroma() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = CodecProfile::Main;
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 6;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let make = |total| Hevc::new(18, 16, FrameRate::FPS_25, &om, codes, total, None).unwrap();
        let (mut trial, mut ordinary) = (make(12), make(6));
        let picture = |y, cr| {
            let mut p = Planes { y: vec![y; 18 * 16], u: vec![128; 9 * 8], v: vec![128; 9 * 8] };
            *p.v.last_mut().unwrap() = cr;
            Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(p)))
        };
        let a = picture(48, 128);
        let b = picture(192, 128);
        // Reusing A by owner leaves B in scratch. The next A is a fresh
        // allocation. Then only the final word of a short Cr block changes.
        let frames = [a.clone(), b.clone(), a, picture(48, 128), picture(48, 129), picture(48, 128)];
        for (i, px) in frames.iter().enumerate() {
            let index = i as u64;
            let hints = Priors { index, size: (18, 16), source: None, repeated_rows: None, still_input: i >= 3, search: Vec::new() };
            let expected = ordinary.encode(px, index).unwrap();
            let actual = trial.encode_shared(px, index, Some(&hints)).unwrap();
            assert_eq!(actual.len(), expected.len());
            assert_eq!((&actual[0].data, actual[0].key, actual[0].cto), (&expected[0].data, expected[0].key, expected[0].cto));
            assert_eq!(trial.enc.last_reconstruction(), ordinary.enc.last_reconstruction());
            let retained = &trial.gop.as_ref().unwrap().frames;
            assert!(hold::same(&px.planes(8, 18, 16).unwrap(), &retained[i].input));
            if i == 3 {
                assert!(retained[i].same_picture(&retained[i - 1]));
                assert!(hold::same(&b.planes(8, 18, 16).unwrap(), &trial.planes.buf));
            }
        }
    }

    fn check_hevc(profile: CodecProfile, mode: RateControlMode, interval: u32, frames: &[u8], skipped: usize) {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = profile;
        om.codec.rate_control = mode;
        om.bitrate_kbps = 50;
        om.keyframe_interval = interval;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let mut movie = Hevc::new(16, 16, FrameRate::new(30, 1), &om, codes, frames.len() as u64, None).unwrap();
        let mut reference = craft_video::hevc::Encoder::new(movie.enc.config().clone()).unwrap();
        let mut p = Planes::default();
        for (i, &id) in frames.iter().enumerate() {
            // C and D have the same rounded luma at both bit depths, but different chroma.
            let color = match id {
                b'C' => [255, 0, 0, 255],
                b'D' => [0, 54, 216, 255],
                b'A' => [0, 0, 0, 255],
                _ => [255; 4],
            };
            let rgba = color.repeat(16 * 16);
            rgba_to_yuv420_bits(&rgba, 16, 16, movie.bits, &mut p.y, &mut p.u, &mut p.v);
            let frame = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 16, uv_stride: 8 };
            let expected = reference.encode(&frame).unwrap();
            let packets = movie.encode(&Pixels::Rgba(rgba.clone()), i as u64).unwrap();
            assert_eq!(packets.len(), 1);
            let actual = &packets[0];
            assert_eq!((&actual.data, actual.key, actual.cto), (&expected.data, expected.keyframe, 0), "frame {i}");
        }
        assert!(movie.flush().unwrap().is_empty());
        // Native timestamps start at zero and count only pictures submitted to this encoder.
        let probe = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 16, uv_stride: 8 };
        let skipped = if cfg!(target_arch = "wasm32") { 0 } else { skipped };
        assert_eq!(movie.enc.encode(&probe).unwrap().pts as usize, frames.len() - skipped);
    }

    #[test]
    fn hevc_matches_continuous_encoding_across_gop_boundaries() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            check_hevc(profile, RateControlMode::Quality, 3, b"ABCABCABDABDA", 6);
        }
        check_hevc(CodecProfile::Main, RateControlMode::Quality, 1, b"AAABB", 3);
        check_hevc(CodecProfile::Main, RateControlMode::Bitrate, 3, b"ABCABCABCABD", 0);
        // Sustained misses turn off caching, even when the final group repeats.
        check_hevc(CodecProfile::Main, RateControlMode::Quality, 3, b"ABCABDABCABDABCABDABD", 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn main10_cache_keeps_the_conversion_planes_through_a_late_miss() {
        use effectcraft_project::render_queue::{Channels, OutputFormat, RenderSettings};
        use effectcraft_project::{Comp, ItemId, Project};
        use effectcraft_raster::Image;

        let rate = FrameRate::new(30, 1);
        let mut comp = Comp::new(17, 15, rate, effectcraft_time::Tick::from_seconds_f64(1.0));
        comp.background = [0.25, 0.75, 0.125];
        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc32;
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        om.codec.profile = CodecProfile::Main10;
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 3;
        let job = crate::Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: ItemId(0),
            settings: &RenderSettings::default(),
            output: &om,
            path: "/a/movie.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = crate::Cx::new(&job);
        let codes = crate::encode::output_codes(&cx.project.settings, Channels::Rgb);
        let mut movie = Hevc::new(16, 16, rate, &om, codes, 9, None).unwrap();
        let input = movie.input(cx.project.settings.bit_depth);
        let mut reference = craft_video::hevc::Encoder::new(movie.enc.config().clone()).unwrap();
        let mut img = Image::new(17, 15);
        // Crop one column and pad a row. Only one sub-byte grey step changes
        // between B and C, after two hits in the third group.
        for (i, id) in b"AABAABAAC".iter().enumerate() {
            img.data.fill([0.1, 0.2, 0.0, 0.25]);
            let grey = match *id {
                b'A' => 0.25,
                b'B' => 0.5001,
                _ => 0.5015,
            };
            img.data[0] = [grey, grey, grey, 1.0];
            img.data[1] = [f32::NAN, 2.0, -1.0, 0.5];
            let pixels = input.pack(&cx, &comp, &img, Channels::Rgb, 16, 16);
            let Pixels::Hevc10(shared) = &pixels else { panic!("expected shareable deep planes") };
            let fallback = Input::Main10 { share_with_gop: false }.pack(&cx, &comp, &img, Channels::Rgb, 16, 16);
            let Pixels::Yuv420(_, Frame420::Bits10(p)) = fallback else { panic!("expected ordinary deep planes") };
            assert_eq!(shared.as_ref(), &p);
            let expected = reference.encode(&craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 16, uv_stride: 8 }).unwrap();
            let packets = movie.encode(&pixels, i as u64).unwrap();
            assert_eq!(packets.len(), 1);
            assert_eq!((&packets[0].data, packets[0].key), (&expected.data, expected.keyframe));
            let cached = &movie.gop.as_ref().unwrap().frames;
            if matches!(i, 0 | 2 | 8) {
                assert!(Arc::ptr_eq(&cached[i % 3].input, shared), "new picture copied at {i}");
            } else {
                assert!(Arc::ptr_eq(&cached[0].input, &cached[1].input));
                assert!(!Arc::ptr_eq(&cached[i % 3].input, shared), "hit replaced the retained input");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn shortening_the_unsubmitted_hevc_run_matches_fresh_main10_sharing() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = CodecProfile::Main10;
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 3;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let make = |end| Hevc::new(16, 16, FrameRate::new(30, 1), &om, codes, end, None).unwrap();
        let shares = |encoder: &Hevc<'_>| matches!(encoder.input(BitDepth::Bpc32), Input::Main10 { share_with_gop: true });
        for end in [3, 7] {
            let mut initial = make(12);
            assert!(shares(&initial));
            assert!(initial.shorten_unstarted(end));
            let fresh = make(end);
            assert_eq!(shares(&initial), shares(&fresh));
            assert_eq!(initial.gop.map(|g| g.end), fresh.gop.map(|g| g.end));
        }
    }

    #[test]
    fn hevc_rejects_unbounded_or_incomplete_groups() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(16, 16, 30, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 0;
        assert!(GopCache::new(&cfg, 120).is_none());
        cfg.keyint = u32::MAX;
        assert!(GopCache::new(&cfg, i64::MAX as u64).is_none());
        cfg.keyint = 12;
        assert!(GopCache::new(&cfg, 23).is_none());
        cfg.width = u32::MAX;
        cfg.height = u32::MAX;
        assert!(GopCache::new(&cfg, 120).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hevc_budget_counts_held_planes_once_and_every_packet() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(16, 16, 30, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 3;
        let mut cache = GopCache::new(&cfg, 6).unwrap();
        let input = || Planes { y: vec![16; 256], u: vec![128; 64], v: vec![128; 64] };
        let mut packet = Packet { data: vec![0; 10], key: true, cto: 0 };
        let budget = 16 * 16 * 3 + 2 * packet.data.len();
        assert!(cache.remember(HevcPlanes::Borrowed(&input()), &packet, budget, None, Predecessor::Unchecked));
        packet.key = false;
        assert!(cache.remember(HevcPlanes::Borrowed(&input()), &packet, budget, None, Predecessor::Unchecked));
        assert!(!cache.remember(HevcPlanes::Borrowed(&input()), &packet, budget, None, Predecessor::Unchecked));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn group_owners_distinguish_sparse_patches_on_the_same_base() {
        let mut cfg = craft_video::hevc::EncoderConfig::new(64, 32, 30, 1);
        cfg.rate = craft_video::hevc::RateControl::ConstantQp(20);
        cfg.keyint = 4;
        let mut cache = GopCache::new(&cfg, 8).unwrap();
        let picture = |v| {
            let mut p = Planes { y: vec![16; 64 * 32], u: vec![128; 32 * 16], v: vec![128; 32 * 16] };
            p.v[511] = v;
            Arc::new(p)
        };
        let (a, b, c) = (picture(128), picture(129), picture(130));
        let owner = |p: &Arc<Planes<u16>>| still::Source::Deep(Arc::downgrade(p));
        for (i, p) in [&a, &b, &b, &c].into_iter().enumerate() {
            let packet = Packet { data: vec![i as u8], key: i == 0, cto: 0 };
            assert!(cache.remember(HevcPlanes::Shared(p), &packet, 3 * 64 * 32 * 3, Some(owner(p)), Predecessor::Unchecked));
        }
        assert!(cache.frames[1..].iter().all(|slot| slot.changes.is_some() && Arc::ptr_eq(&slot.input, &a)));
        assert!(cache.known_hit(4, &owner(&c)).is_none());
        assert!(cache.known_hit(5, &owner(&a)).is_none());
        assert_eq!(cache.known_hit(6, &owner(&b)).unwrap().data, cache.frames[2].packet.data);
        assert!(cache.known_hit(7, &owner(&b)).is_none());
        assert!(cache.known_hit(7, &owner(&c)).is_some());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn sparse_gop_replay_and_chroma_divergence_match_continuous_packets() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        om.codec.profile = CodecProfile::Main10;
        om.keyframe_interval = 6;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let mut movie = Hevc::new(128, 80, FrameRate::new(30, 1), &om, codes, 18, None).unwrap();
        let mut reference = craft_video::hevc::Encoder::new(movie.enc.config().clone()).unwrap();
        // Scale the budget down to three full pictures, including scratch.
        let budget = 3 * 128 * 80 * 3;
        let mut cache = GopCache::new(movie.enc.config(), 18).unwrap();
        for i in 0..18 {
            let mut p = Planes { y: vec![96; 128 * 80], u: vec![512; 64 * 40], v: vec![512; 64 * 40] };
            let pos = i % 6;
            p.y[pos * 128..pos * 128 + 18].fill(800);
            p.u[pos] += pos as u16;
            p.v[63] += u16::from(i == 17);
            let frame = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 128, uv_stride: 64 };
            let expected = reference.encode(&frame).unwrap();
            let p = Arc::new(p);
            let packets = movie.encode(&Pixels::Hevc10(Arc::clone(&p)), i as u64).unwrap();
            assert_eq!(packets.len(), 1);
            let actual = &packets[0];
            assert_eq!((&actual.data, actual.key, actual.cto), (&expected.data, expected.keyframe, 0), "picture {i}");
            if i < 6 {
                assert!(cache.remember(HevcPlanes::Shared(&p), actual, budget, None, Predecessor::Unchecked));
                if i == 5 {
                    std::mem::swap(movie.gop.as_mut().unwrap(), &mut cache);
                }
            }
        }
        // The second group hit in full. The last required five catch-up
        // submissions and a fresh encode even for a one-code chroma change.
        let p = Planes { y: vec![96; 128 * 80], u: vec![512; 64 * 40], v: vec![512; 64 * 40] };
        let probe = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 128, uv_stride: 64 };
        assert_eq!(movie.enc.encode(&probe).unwrap().pts, 12);
        assert!(movie.gop.as_ref().unwrap().frames.last().unwrap().matches(&{
            let mut last = p;
            last.y[640..658].fill(800);
            last.u[5] += 5;
            last.v[63] += 1;
            last
        }));
    }

    #[test]
    fn hevc_stop_request_ends_the_replay_of_a_cached_prefix() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 3;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let stop = AtomicBool::new(false);
        let mut movie = Hevc::new(16, 16, FrameRate::new(30, 1), &om, codes, 6, Some(&stop)).unwrap();
        let (black, white) = ([0, 0, 0, 255].repeat(16 * 16), vec![255; 16 * 16 * 4]);
        // A whole group, then two cache hits: the encoder is two pictures behind.
        for i in 0..5 {
            movie.encode(&Pixels::Rgba(black.clone()), i).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        // wasm32 keeps no cache, so it has nothing to replay.
        assert_eq!(matches!(movie.encode(&Pixels::Rgba(white.clone()), 5), Err(ExportError::Cancelled)), !cfg!(target_arch = "wasm32"));
    }

    #[test]
    fn ten_bit_half_codes_round_after_scaling() {
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        for (rgb, channel, half) in [([232, 74, 1], 0, 415.5f32), ([61, 45, 0], 1, 426.5), ([83, 19, 0], 2, 627.5)] {
            let [r, g, b] = rgb;
            rgba_to_yuv420_bits(&[r, g, b, 255], 1, 1, 10, &mut y, &mut u, &mut v);
            assert_eq!([y[0], u[0], v[0]][channel], half.round() as u16);
        }
    }

    #[test]
    fn ten_bit_planes_scale_eight_bit_ones() {
        let rgba = [255u8, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255];
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        rgba_to_yuv420_bits(&rgba, 2, 2, 8, &mut y, &mut u, &mut v);
        assert_eq!((y[0], y[1]), (235, 16));
        rgba_to_yuv420_bits(&rgba, 2, 2, 10, &mut y, &mut u, &mut v);
        assert_eq!((y[0], y[1]), (940, 64));
        assert_eq!(u.len(), 1);
    }

    #[test]
    fn full_cells_match_the_same_pixels_with_an_odd_border() {
        // The odd frame uses per-pixel division, round() and row accumulators.
        let (w, h) = (512, 256);
        let mut seed = 11u32;
        let mut rgba = vec![0; 4 * w * h];
        for byte in &mut rgba {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        // Two cells from a seeded RGB search with order-sensitive Cb ties
        // at 8 and 10 bits respectively.
        rgba[..16].copy_from_slice(&[182, 111, 196, 255, 157, 35, 177, 255, 78, 225, 55, 255, 85, 120, 168, 255]);
        rgba[w * 4..][..16].copy_from_slice(&[88, 80, 243, 255, 215, 23, 101, 255, 176, 237, 59, 255, 79, 37, 94, 255]);
        let mut padded = rgba.clone();
        padded.resize(padded.len() + w * 4, 255);
        let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
        for bits in [8, 10] {
            let mut reference = Planes::default();
            rgba_to_yuv420_bits(&padded, w, h + 1, bits, &mut reference.y, &mut reference.u, &mut reference.v);
            rgba_to_yuv420_bits(&rgba, w, h, bits, &mut y, &mut u, &mut v);
            assert_eq!(y, reference.y[..w * h]);
            assert_eq!(u, reference.u[..w * h / 4]);
            assert_eq!(v, reference.v[..w * h / 4]);
        }
    }

    #[test]
    fn codec_options_map_to_encoder_settings() {
        let mut om = OutputModule::for_format(effectcraft_project::render_queue::OutputFormat::Hevc);
        om.codec.profile = CodecProfile::Main10;
        om.codec.level = Some(41);
        om.codec.rate_control = RateControlMode::Quality;
        om.codec.quality = 100;
        om.keyframe_interval = 12;
        let rate = FrameRate::new(30, 1);
        let h = hevc_config(64, 32, rate, &om);
        assert_eq!(h.profile, craft_video::hevc::Profile::Main10);
        assert_eq!(h.level_idc, Some(123));
        assert_eq!(h.rate, craft_video::hevc::RateControl::ConstantQp(4));
        assert_eq!(h.keyint, 12);
        let a = av1_config(64, 32, rate, &om);
        assert_eq!((a.bit_depth, a.level_idx, a.keyint), (10, Some(9), 12));
        om.codec.rate_control = RateControlMode::Bitrate;
        om.keyframe_interval = 0;
        om.bitrate_kbps = 3000;
        let a = av1_config(64, 32, rate, &om);
        assert_eq!((a.rate, a.keyint), (craft_video::av1::RateControl::Bitrate { kbps: 3000 }, 60));
    }
}
