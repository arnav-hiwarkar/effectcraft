mod annex;
mod avc;
mod capabilities;
mod encoder;
mod hevc;
mod intel;
#[cfg(any(windows, test))]
mod mf;
mod modes;
mod nvenc;
mod nvenc_cq;
mod packets;
mod picture;
mod tail;
mod vaapi;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows::FileExt;
use std::fs::File;
use std::io::{self, BufRead, Read, Result, Write};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use craft_hwencode::{Codec, Colour, Profile, Range};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use capabilities::{PictureCapabilities, Refusal};
use encoder::{Encoder, Install};
use nvenc::{Trace, Trial};
use picture::{Picture, Retained};

const DELAY: u64 = 8;
const MAX_FILE: u64 = 256 << 20;
const MAX_LINE: u64 = 1 << 20;

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Region {
    offset: u64,
    len: u64,
}

impl Region {
    fn end(self, min: u64, limit: u64) -> Result<u64> {
        let end = self.offset.checked_add(self.len).ok_or_else(|| invalid("region overflow"))?;
        if self.offset < min || self.len == 0 || end > limit.min(MAX_FILE) {
            return Err(invalid("overlapping or out-of-bounds exchange regions"));
        }
        Ok(end)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    #[serde(rename = "in")]
    input: Region,
    out: Region,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plane {
    offset: u64,
    stride: u32,
    size: [u32; 2],
    len: u64,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Surface {
    Nv12,
    P010le,
    Unsupported,
}

// Accept only strings, never a numeric variant index or externally tagged object.
// Unknown names go through the ordinary per-frame error path.
impl<'de> Deserialize<'de> for Surface {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Layout;
        impl serde::de::Visitor<'_> for Layout {
            type Value = Surface;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a surface layout string")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> std::result::Result<Surface, E> {
                Ok(match name {
                    "nv12" => Surface::Nv12,
                    "p010le" => Surface::P010le,
                    _ => Surface::Unsupported,
                })
            }
        }
        d.deserialize_str(Layout)
    }
}

impl Surface {
    fn for_depth(depth: u8) -> Self {
        match depth {
            8 => Self::Nv12,
            10 => Self::P010le,
            _ => Self::Unsupported,
        }
    }
}

enum Input<'a> {
    Planar(&'a [Plane; 3]),
    Surface(Surface),
    Repeat { previous: u64, frame: u64 },
    Patch { previous: u64, frame: u64, spans: &'a [[u32; 2]] },
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    job: u64,
    device: String,
    codec: Codec,
    profile: Profile,
    #[serde(default = "eight")]
    bit_depth: u8,
    width: u32,
    height: u32,
    rate: [u32; 2],
    bitrate_kbps: u32,
    hevc_cqp: Option<u8>,
    // Recognize presence solely to refuse the job. Never treat null, false
    // or an empty map as permission to drop a requested picture control.
    #[serde(default, deserialize_with = "requested")]
    roi: bool,
    #[serde(default, deserialize_with = "requested")]
    qp_map: bool,
    #[serde(default, deserialize_with = "requested")]
    picture_qp: bool,
    #[serde(default, deserialize_with = "nvenc_cq::target_object")]
    nvenc_cq: Option<nvenc_cq::Target>,
    keyint: u32,
    colour: Colour,
    slots: Vec<Slot>,
    // Chosen locally after validation, never accepted from the wire.
    #[serde(skip)]
    vaapi_queue: Option<vaapi::Queue>,
}

fn requested<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d)?;
    Ok(true)
}

fn eight() -> u8 {
    8
}

const FORMATS: [(Codec, Profile, u8); 3] = [(Codec::H264, Profile::High, 8), (Codec::Hevc, Profile::Main, 8), (Codec::Hevc, Profile::Main10, 10)];

fn formats(api: &str) -> impl Iterator<Item = (Codec, Profile, u8)> {
    FORMATS.into_iter().filter(move |&(_, _, depth)| api != "mf" || depth == 8)
}

impl Open {
    fn codec_name(&self) -> &'static str {
        if self.codec == Codec::Hevc { "hevc" } else { "h264" }
    }

    fn sample_bytes(&self) -> u32 {
        if self.bit_depth == 10 { 2 } else { 1 }
    }

    fn control_refusal(&self) -> Option<Refusal> {
        (self.roi || self.qp_map || self.picture_qp).then_some(Refusal::NoRegionalReadback)
    }

    fn validate(&self, api: &str, len: u64) -> Result<u64> {
        if let Some(reason) = self.control_refusal() {
            return Err(invalid(reason.message()));
        }
        let [n, d] = self.rate;
        match (self.hevc_cqp, self.nvenc_cq, self.bitrate_kbps) {
            (None, None, 1..=500_000) => {}
            (Some(1..=51), None, 0) if self.codec == Codec::Hevc && self.keyint >= 2 => {}
            (None, Some(target), 0) if target.supports(api, self) => {}
            _ => return Err(invalid("expected bitrate, HEVC fixed QP or capped NVENC target quality")),
        }
        let colour = Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited };
        if self.device != api
            || !formats(api).any(|f| f == (self.codec, self.profile, self.bit_depth))
            || (api == "mf" && self.hevc_cqp.is_some())
            || self.colour != colour
            || !(128..=4096).contains(&self.width)
            || !(128..=2160).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || !(1..=1_000_000).contains(&n)
            || !(1..=1_000_000).contains(&d)
            || n > 240 * d
            || n < d
            || !(1..=10_000).contains(&self.keyint)
            || !(1..=8).contains(&self.slots.len())
        {
            return Err(invalid("unsupported device, format, rate or slot count"));
        }
        let mut end = 0;
        for slot in &self.slots {
            if slot.input.len != self.picture_len() {
                return Err(invalid("expected tightly packed 4:2:0"));
            }
            end = slot.input.end(end, len)?;
            end = slot.out.end(end, len)?;
        }
        Ok(end)
    }

    // The frame handler owns its input bytes and finishes writing the
    // slot's packets before replying. After the final reply the single
    // request loop can lend this exact, gapless prefix to the drain.
    fn flush_reuse_bytes(&self) -> Option<u64> {
        let [first, second] = self.slots.as_slice() else { return None };
        if first.out.len != second.out.len {
            return None;
        }
        let mut end = 0;
        for region in [first.input, first.out, second.input, second.out] {
            if region.offset != end {
                return None;
            }
            end = region.end(end, MAX_FILE).ok()?;
        }
        // For small pictures the output minimum can make the drain larger
        // than both slots. Only the suffix needs extra space in that case.
        first.out.len.checked_mul(DELAY + 1).filter(|need| *need <= MAX_FILE)
    }

    fn check_flush(&self, out: Region, end: u64, file_len: u64) -> Result<()> {
        if out.offset == 0 && end <= file_len && Some(out.len) == self.flush_reuse_bytes() {
            out.end(0, file_len)?;
        } else {
            // Old hosts and layouts with gaps require a disjoint region.
            out.end(end, file_len)?;
        }
        Ok(())
    }

    fn picture_len(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 3 / 2 * u64::from(self.sample_bytes())
    }

    fn slot(&self, index: usize, planes: &[Plane; 3]) -> Result<&Slot> {
        let slot = self.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
        let mut at = slot.input.offset;
        for (p, div) in planes.iter().zip([1, 2, 2]) {
            let (w, h) = (self.width / div, self.height / div);
            let stride = w * self.sample_bytes();
            if p.offset != at || p.stride != stride || p.size != [w, h] || p.len != u64::from(stride) * u64::from(h) {
                return Err(invalid("invalid planar 4:2:0 byte layout"));
            }
            at += p.len;
        }
        Ok(slot)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Request {
    #[serde(rename = "hello")]
    Hello { version: u32, video: u32, frames: String },
    #[serde(rename = "encode.open")]
    Open(Open),
    #[serde(rename = "encode.frame")]
    Frame {
        job: u64,
        frame: u64,
        slot: usize,
        planes: [Plane; 3],
        #[serde(default, deserialize_with = "requested")]
        roi: bool,
        #[serde(default, deserialize_with = "requested")]
        qp_map: bool,
        #[serde(default, deserialize_with = "requested")]
        picture_qp: bool,
    },
    #[serde(rename = "encode.surface")]
    Surface {
        job: u64,
        frame: u64,
        slot: usize,
        layout: Surface,
        #[serde(default, deserialize_with = "requested")]
        roi: bool,
        #[serde(default, deserialize_with = "requested")]
        qp_map: bool,
        #[serde(default, deserialize_with = "requested")]
        picture_qp: bool,
    },
    #[serde(rename = "encode.repeat_surface")]
    Repeat {
        job: u64,
        frame: u64,
        slot: usize,
        previous: u64,
        #[serde(default, deserialize_with = "requested")]
        roi: bool,
        #[serde(default, deserialize_with = "requested")]
        qp_map: bool,
        #[serde(default, deserialize_with = "requested")]
        picture_qp: bool,
    },
    #[serde(rename = "encode.surface_patch")]
    Patch {
        job: u64,
        frame: u64,
        slot: usize,
        previous: u64,
        spans: Vec<[u32; 2]>,
        #[serde(default, deserialize_with = "requested")]
        roi: bool,
        #[serde(default, deserialize_with = "requested")]
        qp_map: bool,
        #[serde(default, deserialize_with = "requested")]
        picture_qp: bool,
    },
    #[serde(rename = "encode.flush")]
    Flush { job: u64, out: Region },
    #[serde(rename = "cancel")]
    Cancel { job: u64 },
    #[serde(rename = "encode.close")]
    Close { job: u64 },
    #[serde(rename = "shutdown")]
    Shutdown,
}

impl Request {
    // Check controls even on otherwise valid repeat and patch requests.
    // Unknown fields still fail strict request decoding.
    fn picture_refusal(&self, expected: u64, caps: PictureCapabilities, source: Option<Retained>) -> Result<Option<Value>> {
        let (job, frame, requested) = match self {
            Self::Frame { job, frame, roi, qp_map, picture_qp, .. }
            | Self::Surface { job, frame, roi, qp_map, picture_qp, .. }
            | Self::Repeat { job, frame, roi, qp_map, picture_qp, .. }
            | Self::Patch { job, frame, roi, qp_map, picture_qp, .. } => (*job, *frame, *roi || *qp_map || *picture_qp),
            _ => return Ok(None),
        };
        let reason = if requested {
            Some(Refusal::NoRegionalReadback)
        } else {
            match self {
                Self::Repeat { .. } => caps.repeat_refusal(source),
                Self::Patch { .. } => caps.patch_refusal(source),
                _ => None,
            }
        };
        let Some(reason) = reason else { return Ok(None) };
        if frame != expected {
            return Err(invalid("out-of-order picture request"));
        }
        let mut reply = reason.reply(job);
        reply["frame"] = json!(frame);
        Ok(Some(reply))
    }
}

enum Headers {
    Avc(avc::Headers),
    Hevc(hevc::Headers),
}

impl Headers {
    fn sample(&mut self, packet: &[u8], plan: &Open) -> Result<avc::Sample> {
        let size = [plan.width, plan.height];
        match self {
            Self::Avc(h) => h.sample(packet, size),
            Self::Hevc(h) => h.sample(packet, size, plan.bit_depth),
        }
    }

    fn record(&self) -> Result<Vec<u8>> {
        match self {
            Self::Avc(h) => h.record(),
            Self::Hevc(h) => h.record(),
        }
    }
}

/// At most one B between anchors. If an anchor arrives early the next
/// packet must contain the skipped picture, even during drain.
#[derive(Default)]
struct Order {
    missing: Option<u64>,
    first_b_pts: Option<i64>,
    last_key: u64,
}

impl Order {
    // After the live probe, the remaining probe tail and each scheduled
    // movie group are separate closed intervals. Check the anchor before
    // exposing its bytes, even if its B picture would arrive on a later call.
    fn check_window(index: u64, pts: i64, preroll: u64, sent: u64, interval: u64) -> Result<()> {
        let shown = u64::try_from(pts).map_err(|_| invalid("negative presentation time"))?;
        match (index.checked_sub(preroll), shown.checked_sub(preroll)) {
            (None, None) => Ok(()),
            (Some(n), Some(p)) if n < sent && p < sent && interval != 0 && n / interval == p / interval => Ok(()),
            _ => Err(invalid("reordered picture crosses the probe, closed group or submitted movie boundary")),
        }
    }

    fn drained(&self, received: u64, preroll: u64, sent: u64) -> Result<()> {
        if self.missing.is_some() || received.checked_sub(preroll) != Some(sent) {
            return Err(invalid("incomplete picture order at drain"));
        }
        Ok(())
    }


    fn accept(&mut self, index: u64, pts: i64, key: bool, b: bool, forced: bool) -> Result<()> {
        let shown = u64::try_from(pts).map_err(|_| invalid("negative presentation time"))?;
        if (forced && !key) || (key && (shown != index || self.missing.is_some())) {
            return Err(invalid("missing or crossed IDR boundary"));
        }
        if key {
            self.last_key = index;
        }
        if let Some(missing) = self.missing {
            if !b || shown != missing {
                return Err(invalid("missing B picture after its anchor"));
            }
            self.missing = None;
            self.first_b_pts.get_or_insert(pts);
        } else if b {
            return Err(invalid("unexpected B picture without a future anchor"));
        } else if shown == index + 1 {
            self.missing = Some(index);
        } else if shown != index {
            return Err(invalid("unexpected picture order"));
        }
        Ok(())
    }
}

fn movie_time(stamp: i64, preroll: u64, step: u32) -> Result<i64> {
    stamp.checked_sub(preroll as i64).and_then(|n| n.checked_mul(i64::from(step))).ok_or_else(|| invalid("movie time overflow"))
}

struct Job {
    plan: Open,
    trial: Trial,
    end: u64,
    encoder: Encoder,
    headers: Headers,
    picture: Picture,
    tail: Option<tail::Tail>,
    scratch: Option<Vec<u8>>,
    cqp_probe: Vec<String>,
    cq_evidence: Option<nvenc_cq::Evidence>,
    b1_probe: Vec<(i64, i64, String)>,
    sent: u64,
    // Counts probe packets too. Movie timestamps start at the next IDR.
    received: u64,
    preroll: u64,
    reorder: bool,
    order: Order,
    bytes: u64,
}

impl Job {
    fn open(install: &Install, mut plan: Open, file: &File) -> Result<Self> {
        let end = plan.validate(install.api, file.metadata()?.len())?;
        let requested = std::env::var_os("EFFECTCRAFT_VAAPI_ASYNC");
        let default = install.vaapi_loop().then_some(std::ffi::OsStr::new("1"));
        plan.vaapi_queue = vaapi::Queue::negotiate(&plan, install.reorder, requested.as_deref().or(default))?;
        let by = Instant::now() + Duration::from_secs(15);
        let reorder = install.reorder;
        if install.api == "nvenc" && install.tail.is_some() && (plan.bitrate_kbps == 0 || plan.keyint < 2) {
            return Err(invalid("NVENC tail requires bitrate and a predicted picture"));
        }
        if install.api == "mf" && reorder && plan.codec != Codec::H264 {
            return Err(invalid("MF B trial requires H.264 High"));
        }
        if reorder && plan.keyint < 3 {
            return Err(invalid("a reordered group needs at least three pictures"));
        }
        if install.trial != Trial::Off && plan.hevc_cqp.is_some() {
            return Err(invalid("NVENC trials cannot override fixed QP"));
        }
        if install.trial != Trial::Off && plan.keyint <= nvenc::CUT as u32 {
            return Err(invalid("NVENC trial needs a GOP longer than the probe cut"));
        }
        if let Some(target) = plan.nvenc_cq {
            if !install.supports_cq(plan.codec) {
                return Err(invalid("NVENC target quality conflicts with provider settings"));
            }
            let mut recycled = None;
            let evidence = target.reference(|point| {
                let arm = Open { nvenc_cq: Some(point), ..plan.clone() };
                let (job, trace) = Self::probe(install, arm, end, by, Trial::Off, false, recycled.take())?;
                recycled = Some(job.drain_probe(file, by)?);
                Ok(trace)
            })?;
            let (mut job, live) = Self::probe(install, plan, end, by, Trial::Off, false, recycled)?;
            evidence.verify_live(live)?;
            job.cq_evidence = Some(evidence);
            return Ok(job);
        }
        if matches!(install.trial, Trial::Off | Trial::Control) {
            return Self::probe(install, plan, end, by, install.trial, false, None).map(|(job, _)| job);
        }
        let mut recycled = None;
        let expected = install.trial.reference(|trial, alternate| {
            let (job, trace) = Self::probe(install, plan.clone(), end, by, trial, alternate, recycled.take())?;
            recycled = Some(job.drain_probe(file, by)?);
            Ok(trace)
        })?;
        let (job, live) = Self::probe(install, plan, end, by, install.trial, false, recycled)?;
        if live != expected {
            return Err(invalid("live NVENC probe did not reproduce the trial"));
        }
        Ok(job)
    }

    // No movie input exists. Validate every trailing packet and the exit
    // status before reusing just the input picture in the next session.
    fn drain_probe(mut self, file: &File, by: Instant) -> Result<Picture> {
        let drain = self.encoder.close_input(by).and_then(|()| self.deliver(file, Region { offset: 0, len: 0 }, 0, by));
        let result = drain
            .and_then(|_| self.order.drained(self.received, self.preroll, 0))
            .and_then(|_| self.encoder.finish(by));
        result.map_err(|error| self.encoder.probe_error(error, by))?;
        Ok(self.picture)
    }

    fn probe(install: &Install, plan: Open, end: u64, by: Instant, trial: Trial, alternate: bool, recycled: Option<Picture>) -> Result<(Self, Trace)> {
        if Instant::now() >= by {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "encoder probe deadline exceeded"));
        }
        let reorder = install.reorder;
        let preroll = install.preroll();
        let mut encoder = Encoder::start(install, &plan, trial)?;
        let mut picture = recycled.unwrap_or_else(|| Picture::black(&plan));
        let mut headers = if plan.codec == Codec::Hevc { Headers::Hevc(hevc::Headers::new(reorder)) } else { Headers::Avc(avc::Headers::new(reorder)) };
        // Probe a second, forced IDR before accepting user input. A driver
        // that emits an ordinary I picture or CRA cannot start this movie.
        let mut cqp_probe = Vec::new();
        let mut b1_probe = Vec::new();
        let mut b1_bytes = 0usize;
        let mut order = Order::default();
        let received = install.forced_probe() + 1;
        let mut trace = Trace::default();
        #[cfg(windows)]
        let mut annex_b = Vec::new();
        let result = encoder.preroll(
            &mut picture,
            install.probe_inputs(&plan),
            received,
            by,
            |picture, frame| {
                #[cfg(windows)]
                if install.api == "mf" {
                    mf::paint(&mut picture.bytes, frame, reorder);
                    return;
                }
                if plan.nvenc_cq.is_some() && frame == 0 {
                    nvenc_cq::texture(&mut picture.bytes, &plan);
                }
                if trial != Trial::Off {
                    nvenc::paint(&mut picture.bytes, &plan, frame as usize, alternate, install.trial.prefix());
                } else if reorder {
                    picture.probe_motion(&plan, frame);
                }
            },
            |index, packet| {
                let sample = headers.sample(&packet.bytes, &plan)?;
                #[cfg(windows)]
                if install.api == "mf" {
                    annex_b.extend_from_slice(&packet.bytes);
                }
                trace[index as usize] = sample.slice_len;
                let forced = index == 0 || index == install.forced_probe();
                let nvenc_tail = install.api == "nvenc" && install.tail.is_some();
                if (trial != Trial::Off || plan.nvenc_cq.is_some() || nvenc_tail) && sample.key && !forced {
                    return Err(invalid("unexpected IDR in NVENC comparison"));
                }
                order.accept(index, packet.pts, sample.key, sample.b, forced)?;
                if install.modes.b1() || (install.api == "mf" && reorder) {
                    // Keep the four complete samples below the v1 line limit
                    // after base64, including room for the configuration.
                    b1_bytes = b1_bytes.saturating_add(sample.data.len());
                    if b1_bytes > 512 * 1024 {
                        return Err(invalid("reordered VBR probe too large"));
                    }
                    b1_probe.push((packet.pts, packet.dts, base64(&sample.data)));
                }
                if plan.hevc_cqp.is_some() {
                    // Fit three complete black samples plus config in one v1
                    // reply. Never truncate a sample to make a probe pass.
                    if sample.data.len() > 192 * 1024 || (index == 1 && sample.key) {
                        return Err(invalid("fixed-QP probe too large or missing predicted picture"));
                    }
                    cqp_probe.push(base64(&sample.data));
                }
                Ok(())
            },
        );
        result.map_err(|error| encoder.probe_error(error, by))?;
        if reorder && order.first_b_pts.is_none() {
            return Err(invalid("no reordered B picture in the live probe"));
        }
        #[cfg(windows)]
        if install.api == "mf" {
            mf::verify(install.program.command(), &plan, annex_b, install.mf_compact, reorder, by)?;
        }
        encoder.active(by)?;
        let tail = install.tail;
        let job = Self {
            plan,
            trial,
            end,
            encoder,
            headers,
            picture,
            tail,
            scratch: None,
            cqp_probe,
            b1_probe,
            cq_evidence: None,
            sent: 0,
            received,
            preroll,
            reorder,
            order,
            bytes: 0,
        };
        Ok((job, trace))
    }

    fn frame(&mut self, file: &File, frame: u64, slot: usize, input: Input<'_>) -> Result<Vec<Value>> {
        if frame != self.sent || frame >= i64::MAX as u64 / u64::from(self.plan.rate[1]) {
            return Err(invalid("invalid input frame number"));
        }
        let by = Instant::now() + Duration::from_secs(20);
        let verify_only = self.tail.map(|tail| tail.verify_only(frame)).transpose()?.unwrap_or(false);
        let out = if verify_only {
            self.picture.verify_hold(&mut self.scratch, file, &self.plan, slot, input)?
        } else {
            let out = self.encoder.upload(&mut self.picture, file, &self.plan, slot, input, by)?;
            if self.tail.is_some_and(|tail| frame + 1 == tail.inputs()) {
                self.encoder.close_input(by)?;
            }
            out
        };
        self.sent += 1;
        // All input bytes now belong to the helper. A slot reply can
        // precede pipe completion, but the packet delay still applies.
        let due = self.sent.saturating_sub(DELAY);
        if due == 0 {
            return Ok(vec![]);
        }
        self.deliver(file, out, due, by)
    }

    fn flush(&mut self, file: &File, out: Region) -> Result<Vec<Value>> {
        self.plan.check_flush(out, self.end, file.metadata()?.len())?;
        let by = Instant::now() + Duration::from_secs(20);
        match self.tail {
            Some(tail) if tail.frames != self.sent => return Err(invalid("incomplete held movie submissions")),
            Some(_) => {} // EOF was sent with the first picture of the suffix.
            None => self.encoder.close_input(by)?,
        }
        let batch = self.deliver(file, out, self.sent, by)?;
        self.order.drained(self.received, self.preroll, self.sent)?;
        self.encoder.finish(by)?;
        Ok(batch)
    }

    fn deliver(&mut self, file: &File, out: Region, due: u64, by: Instant) -> Result<Vec<Value>> {
        let mut batch = Vec::new();
        let mut offset = 0u64;
        while self.received < self.preroll + due {
            let packet = self.encoder.packet(by)?;
            let sample = self.headers.sample(&packet.bytes, &self.plan)?;
            let index = self.received;
            self.received += 1;
            let frame = index.checked_sub(self.preroll);
            // Preserve the existing maximum-gap policy for zero-B jobs.
            // Reordered jobs also require every scheduled cut at its exact PTS.
            let interval = u64::from(self.plan.keyint);
            if self.reorder {
                Order::check_window(index, packet.pts, self.preroll, self.sent, interval)?;
            }
            self.trial.check_delayed_idr(index, self.preroll, interval, sample.key)?;
            if frame.is_none() && self.plan.nvenc_cq.is_some() && sample.key && index - self.order.last_key != interval {
                return Err(invalid("unexpected IDR in trailing NVENC target quality probe"));
            }
            let forced = frame.is_some_and(|n| n == 0 || index - self.order.last_key >= interval || (self.reorder && n.is_multiple_of(interval)));
            self.order.accept(index, packet.pts, sample.key, sample.b, forced)?;
            if frame.is_none() {
                continue;
            }
            let len = sample.data.len() as u64;
            if len > out.len - offset {
                return Err(io::Error::new(io::ErrorKind::FileTooLarge, "sample exceeds exchange region"));
            }
            file.write_all_at(&sample.data, out.offset + offset)?;
            let pts = movie_time(packet.pts, self.preroll, self.plan.rate[1])?;
            let dts = movie_time(packet.dts, self.preroll, self.plan.rate[1])?;
            batch.push(json!({"offset":offset,"len":len,"pts":pts,"dts":dts,"key":sample.key}));
            offset += len;
            self.bytes = self.bytes.checked_add(len).ok_or_else(|| invalid("video byte count overflow"))?;
        }
        Ok(batch)
    }
}

fn base64(bytes: &[u8]) -> String {
    const SYMBOLS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut word = [0; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(word);
        for i in 0..4 {
            text.push(if i > chunk.len() { '=' } else { SYMBOLS[((bits >> (18 - 6 * i)) & 63) as usize] as char });
        }
    }
    text
}

fn say(reply: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "@ec-helper {reply}")?;
    out.flush()
}

fn hello(install: &Install, caps: PictureCapabilities) -> Result<()> {
    let api = install.api;
    let encode: Vec<_> = formats(api)
        .filter(|(codec, _, _)| api != "mf" || !install.reorder || *codec == Codec::H264)
        .filter_map(|(codec, profile, depth)| {
            let mut modes = install.modes.controls(codec).to_vec();
            if install.supports_cq(codec) {
                modes.push("nvenc_cq");
            }
            if modes.is_empty() {
                return None;
            }
            Some(json!({
                "codec":codec, "profiles":[profile], "bit_depths":[depth],
                "surface_formats":[Surface::for_depth(depth)], "repeat_surface":caps.repeat_surface(),
                "picture_capabilities_v1":caps,
                "min_size":[128,128], "max_size":[4096,2160], "rate_control":modes
            }))
        })
        .collect();
    say(json!({
        "op":"hello", "version":1, "name":"External H.264 and HEVC provider",
        "helper_version":env!("CARGO_PKG_VERSION"), "loads":[],
        "video":{"version":1, "app_min":"0.25.0", "devices":[{
            "id":api, "name":api, "api":api, "driver":"operator installation",
            "encode":encode,
            "decode":[]
        }]}
    }))
}

fn request(input: &mut impl BufRead) -> Result<Option<Request>> {
    let mut buf = Vec::new();
    let n = input.take(MAX_LINE + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > MAX_LINE || buf.last() != Some(&b'\n') {
        return Err(invalid("truncated or oversized request"));
    }
    serde_json::from_slice(&buf).map(Some).map_err(|_| invalid("invalid video request"))
}

// A failed nested process used to look like a clean capability refusal.
// End this one-job bridge on a confirmed crash or stall so the host charges
// the selected device. Transient I/O errors must not seed the plan cache.
fn open_error(job: u64, error: io::Error) -> Result<Value> {
    let code = match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::ConnectionAborted => return Err(error),
        io::ErrorKind::InvalidData => "unsupported",
        io::ErrorKind::OutOfMemory => "out_of_memory",
        _ => "encoder",
    };
    Ok(json!({"op":"error","job":job,"code":code,"message":error.to_string()}))
}

pub fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--effectcraft-helper")) {
        return Err(invalid("expected --effectcraft-helper"));
    }
    let trial = args.next();
    let tuning = match trial.as_deref() {
        None => None,
        Some(arg) if args.next().is_none() => Some(arg.to_str().ok_or_else(|| invalid("invalid encoder trial"))?),
        _ => return Err(invalid("unexpected helper arguments")),
    };
    let install = Install::load(tuning)?;
    let mut input = io::stdin().lock();
    let Some(Request::Hello { version: 1, video: 1, frames }) = request(&mut input)? else {
        return Err(invalid("expected video helper v1 hello"));
    };
    let file = File::options().read(true).write(true).open(frames)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("expected a regular exchange file"));
    }
    let caps = PictureCapabilities::new(install.api, install.tail.is_some());
    hello(&install, caps)?;
    // One export per process. Keep a failed id until cancellation, ignoring
    // any other already-pipelined frames for that job.
    let mut id = 0;
    let mut active = None;
    let mut ended = false;
    while let Some(req) = request(&mut input)? {
        match req {
            Request::Open(plan) if id == 0 && plan.job != 0 => {
                id = plan.job;
                if let Some(reason) = plan.control_refusal() {
                    say(reason.reply(id))?;
                    continue;
                }
                match Job::open(&install, plan, &file) {
                    Ok(mut job) => {
                        let config = base64(&job.headers.record()?);
                        let mut reply = json!({"op":"encode.opened","job":id,"codec_config":config,
                            "delay":DELAY,"reorder":u32::from(job.reorder),"hardware":true,
                            "requested_intel":install.intel_trial.map(intel::Trial::label),
                            "provider":install.api,"probe_frames":job.preroll,
                            // Only Job::open has validated both IDRs and checked that
                            // the same encoder is still running. Buffered input is
                            // not evidence of that many checked output packets.
                            "live_probe":{"kind":"forced_idr","codec":job.plan.codec_name(),
                                "width":job.plan.width,"height":job.plan.height,
                                "rate":job.plan.rate,"keyint":job.plan.keyint,
                                "checked_packets":job.received},
                            "profile":job.plan.profile,"bit_depth":job.plan.bit_depth,
                            // Even a matching slice QP cannot identify the driver's rate mode.
                            "requested_rate":install.rate.receipt(&job.plan),
                            "applied_rate":null,"rate_readback":null});
                        if let Some(len) = job.plan.flush_reuse_bytes() {
                            reply["flush_reuse_bytes"] = json!(len);
                        }
                        caps.opened(&mut reply, &mut job.picture);
                        if let Some(mode) = install.modes.label() {
                            reply["requested_mode"] = json!(mode);
                            reply["probe_inputs"] = json!(install.probe_inputs(&job.plan));
                        }
                        if install.api == "mf" {
                            reply["d3d11va_verified_frames"] = json!(job.received);
                            if let Some(pts) = job.order.first_b_pts {
                                reply["mf_b_pts"] = json!(pts);
                                reply["probe_inputs"] = json!(install.probe_inputs(&job.plan));
                            }
                            #[cfg(windows)]
                            if install.mf_compact {
                                reply["mf_compact"] = json!({
                                    "inputs":install.probe_inputs(&job.plan),
                                    "readback":mf::readback(job.plan.width, job.plan.height)
                                });
                                if let Some(tail) = job.tail {
                                    reply["mf_compact"]["hold_frames"] = json!(tail.frames);
                                }
                            }
                        }
                        if install.api == "nvenc" && let Some(tail) = job.tail {
                            reply["probe_inputs"] = json!(install.probe_inputs(&job.plan));
                            reply["nvenc_tail"] = json!({"frames":tail.frames,"held":tail.held,"movie_inputs":tail.inputs()});
                        }
                        if let Some(evidence) = job.cq_evidence.take() {
                            reply["probe_inputs"] = json!(install.probe_inputs(&job.plan));
                            reply["nvenc_cq_probe"] = json!(evidence);
                        }
                        if let Some(receipt) = job.trial.receipt() {
                            reply["nvenc_trial"] = receipt;
                        }
                        if let Some(queue) = job.plan.vaapi_queue {
                            reply["requested_vaapi"] = queue.receipt(&job.plan);
                            if let Some(tail) = job.tail {
                                reply["requested_vaapi"]["hold_frames"] = json!(tail.frames);
                                reply["probe_inputs"] = json!(install.probe_inputs(&job.plan));
                            }
                        }
                        if !job.b1_probe.is_empty() {
                            reply["b1_probe"] = json!(std::mem::take(&mut job.b1_probe));
                        }
                        if job.plan.hevc_cqp.is_some() {
                            reply["cqp_probe"] = json!(std::mem::take(&mut job.cqp_probe));
                        }
                        say(reply)?;
                        active = Some(job);
                    }
                    Err(e) => say(open_error(id, e)?)?,
                }
            }
            Request::Cancel { job } if job == id && id != 0 && !ended => {
                active = None;
                ended = true;
                say(json!({"op":"cancelled","job":id}))?;
            }
            Request::Close { job } if job == id && ended => break,
            Request::Shutdown => break,
            Request::Frame { job, .. }
            | Request::Surface { job, .. }
            | Request::Repeat { job, .. }
            | Request::Patch { job, .. }
            | Request::Flush { job, .. }
                if job == id && id != 0 && !ended =>
            {
                let Some(j) = active.as_mut() else { continue };
                // Retire the job before reading a slot, reusing a held
                // picture or submitting bytes. Never retry at scalar QP.
                if let Some(reply) = req.picture_refusal(j.sent, caps, j.picture.source())? {
                    active = None;
                    say(reply)?;
                    continue;
                }
                let (frame, result) = match req {
                    Request::Frame { frame, slot, planes, .. } => (Some(frame), j.frame(&file, frame, slot, Input::Planar(&planes))),
                    Request::Surface { frame, slot, layout, .. } => (Some(frame), j.frame(&file, frame, slot, Input::Surface(layout))),
                    Request::Repeat { frame, slot, previous, .. } => (Some(frame), j.frame(&file, frame, slot, Input::Repeat { previous, frame })),
                    Request::Patch { frame, slot, previous, spans, .. } => {
                        (Some(frame), j.frame(&file, frame, slot, Input::Patch { previous, frame, spans: &spans }))
                    }
                    Request::Flush { out, .. } => (None, j.flush(&file, out)),
                    _ => return Err(invalid("unexpected video operation")),
                };
                match result {
                    Ok(packets) => {
                        say(json!({"op":"encode.packets","job":id,"frame":frame,"packets":packets}))?;
                        if frame.is_none() {
                            let mut receipt = json!({"op":"encode.flushed","job":id,"frames":j.sent,"video_bytes":j.bytes});
                            if let Some(stats) = j.encoder.overlap_receipt() {
                                receipt["amf_qsv_overlap_v1"] = stats;
                            }
                            say(receipt)?;
                            active = None;
                            ended = true;
                        }
                    }
                    Err(e) => {
                        active = None;
                        let code = if e.kind() == io::ErrorKind::FileTooLarge { "packet_too_large" } else { "encoder" };
                        let mut reply = json!({"op":"error","job":id,"code":code,"message":e.to_string()});
                        if let Some(frame) = frame {
                            reply["frame"] = json!(frame);
                        }
                        say(reply)?;
                    }
                }
            }
            _ => return Err(invalid("unexpected request or job id")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_probe_crashes_and_stalls_cannot_turn_into_cacheable_refusals() {
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::ConnectionAborted] {
            assert_eq!(open_error(1, kind.into()).unwrap_err().kind(), kind);
        }
        for kind in [io::ErrorKind::BrokenPipe, io::ErrorKind::OutOfMemory, io::ErrorKind::WouldBlock] {
            assert_ne!(open_error(1, kind.into()).unwrap()["code"], "unsupported");
        }
        assert_eq!(open_error(1, invalid("unsupported profile")).unwrap()["code"], "unsupported");
    }

    #[test]
    fn a_forced_cut_requires_the_previous_pair_to_close_before_the_idr() {
        let mut order = Order::default();
        order.accept(0, 0, true, false, true).unwrap();
        order.accept(1, 2, false, false, false).unwrap();
        assert!(order.accept(2, 2, true, false, true).is_err());
        order.accept(2, 1, false, true, false).unwrap();
        assert!(order.accept(3, 3, false, false, true).is_err());
        order.accept(3, 3, true, false, true).unwrap();
        assert!(order.first_b_pts.is_some());
        assert!(order.accept(4, 3, false, true, false).is_err());
    }

    #[test]
    fn early_anchor_cannot_borrow_the_first_picture_of_the_next_group() {
        let check = |index, pts| Order::check_window(index, pts, 12, 8, 3);
        assert!(check(11, 12).is_err());
        assert!(check(12, 11).is_err());
        assert!(check(14, 15).is_err());
        assert!(check(15, 14).is_err());
        assert!(check(19, 20).is_err());
        assert!(check(13, 14).is_ok());
        assert!(check(14, 13).is_ok());
    }

    #[test]
    fn one_pending_picture_survives_a_delivery_split_but_never_a_drain() {
        let mut order = Order::default();
        order.accept(12, 12, true, false, true).unwrap();
        order.accept(13, 14, false, false, false).unwrap();
        assert!(order.drained(14, 12, 2).is_err());
        assert!(order.accept(14, 15, false, false, false).is_err());
        assert!(order.drained(14, 12, 2).is_err());
        order.accept(14, 13, false, true, false).unwrap();
        assert!(order.drained(15, 12, 3).is_ok());
        assert!(order.drained(15, 12, 4).is_err());
        assert!(order.drained(15, 12, 2).is_err());
    }

    #[test]
    fn trimming_probe_pictures_preserves_negative_dts_and_fractional_rate() {
        let times = [(12, 11), (14, 12), (13, 13), (15, 14)];
        let real = times.map(|(p, d)| (movie_time(p, 12, 1001).unwrap(), movie_time(d, 12, 1001).unwrap()));
        assert_eq!(real, [(0, -1001), (2002, 0), (1001, 1001), (3003, 2002)]);
    }

    #[test]
    fn open_pins_the_provider_and_separates_all_exchange_regions() {
        let raw = json!({
            "op":"encode.open","job":1,"device":"qsv","codec":"h264","profile":"high",
            "width":128,"height":128,"rate":[30000,1001],"bitrate_kbps":1000,"keyint":30,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":24576},"out":{"offset":24576,"len":4096}}]
        });
        let Request::Open(mut plan) = serde_json::from_value(raw.clone()).unwrap() else {
            panic!("expected an open request");
        };
        assert!(plan.validate("qsv", 28672).is_ok());
        assert!(plan.validate("amf", 28672).is_err());
        assert!(plan.validate("qsv", 28671).is_err());
        plan.slots[0].out.offset -= 1;
        assert!(plan.validate("qsv", 28672).is_err());
        plan.slots[0].out.offset = u64::MAX;
        assert!(plan.validate("qsv", u64::MAX).is_err());
        let mut quality = raw;
        quality["vt_quality_permille"] = json!(800);
        assert!(serde_json::from_value::<Request>(quality).is_err());
    }

    #[test]
    fn picture_controls_refuse_the_job_without_falling_back_to_scalar_qp_or_bitrate() {
        for api in ["nvenc", "qsv", "amf", "vaapi"] {
            let mut raw = json!({
                "op":"encode.open","job":7,"device":api,"codec":"hevc","profile":"main",
                "width":128,"height":128,"rate":[30,1],"bitrate_kbps":1000,"keyint":30,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                "slots":[{"in":{"offset":0,"len":24576},"out":{"offset":24576,"len":4096}}]
            });
            for fixed in [false, true] {
                if fixed {
                    raw["bitrate_kbps"] = json!(0);
                    raw["hevc_cqp"] = json!(24);
                }
                let parse = |request| match serde_json::from_value::<Request>(request).unwrap() {
                    Request::Open(plan) => plan,
                    _ => panic!("expected open"),
                };
                assert!(parse(raw.clone()).validate(api, 28672).is_ok());
                for (field, value) in [("roi", json!([{"delta":-3}])), ("qp_map", json!([])), ("picture_qp", json!(22)), ("roi", Value::Null)] {
                    let mut request = raw.clone();
                    request[field] = value;
                    let plan = parse(request);
                    let refusal = plan.control_refusal().unwrap().reply(plan.job);
                    let reply = open_error(plan.job, plan.validate(api, 28672).unwrap_err()).unwrap();
                    assert_eq!(refusal["picture_refusal_v1"], "no_regional_readback");
                    assert_eq!(refusal["message"], reply["message"]);
                    assert_eq!(reply["job"], raw["job"]);
                    assert_eq!(reply["code"], "unsupported");
                }
            }
        }
    }

    #[test]
    fn picture_receipt_matches_legacy_flags_and_patch_admission() {
        let plan: Open = serde_json::from_value(json!({
            "job":31,"device":"qsv","codec":"hevc","profile":"main",
            "width":128,"height":128,"rate":[30,1],"bitrate_kbps":0,"hevc_cqp":24,"keyint":30,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":24576},"out":{"offset":24576,"len":4096}}]
        }))
        .unwrap();
        let patch: Request = serde_json::from_value(json!({
            "op":"encode.surface_patch","job":31,"frame":17,"previous":16,"slot":0,"spans":[[0,8]]
        }))
        .unwrap();
        let mut picture = Picture::black(&plan);
        for (api, held, extended) in [
            ("amf", false, true),
            ("nvenc", false, false),
            ("qsv", false, true),
            ("vaapi", false, false),
            ("nvenc", true, false),
            ("vaapi", true, false),
        ] {
            let caps = PictureCapabilities::new(api, held);
            let mut opened = json!({});
            caps.opened(&mut opened, &mut picture);
            let receipt = &opened["picture_capabilities_v1"];
            assert_eq!(receipt, &json!(caps));
            assert!(caps.repeat_surface() && receipt["repeat_surface"]["status"] == "supported");
            assert_eq!(picture.planar_repeat, extended);
            for (feature, flag) in [("planar_repeat", "planar_repeat_v1"), ("surface_patch", "surface_patch_v1")] {
                assert_eq!(opened.get(flag).and_then(Value::as_bool), extended.then_some(true));
                assert_eq!(receipt[feature]["status"] == "supported", extended);
            }
            for name in ["roi", "qp_map", "picture_qp"] {
                assert!(opened.get(name).is_none());
                assert_eq!(receipt[name]["status"], "refused");
                assert_eq!(receipt[name]["reason"], "no_regional_readback");
            }
            let refused = patch.picture_refusal(17, caps, Some(Retained::Surface)).unwrap();
            assert_eq!(refused.is_none(), extended);
            if let Some(reply) = refused {
                assert_eq!(reply["picture_refusal_v1"], receipt["surface_patch"]["reason"]);
                assert_eq!(reply["code"], "unsupported");
                assert_eq!(reply["frame"], 17);
                assert!(patch.picture_refusal(16, caps, Some(Retained::Surface)).is_err());
            }
        }
    }

    #[test]
    fn repeats_keep_their_source_and_never_promote_planar_bytes_to_a_patch_baseline() {
        let repeat: Request = serde_json::from_value(json!({
            "op":"encode.repeat_surface","job":7,"frame":2,"previous":1,"slot":0
        }))
        .unwrap();
        let patch: Request = serde_json::from_value(json!({
            "op":"encode.surface_patch","job":7,"frame":2,"previous":1,"slot":0,"spans":[[0,2]]
        }))
        .unwrap();
        for (api, held) in [("amf", false), ("qsv", false), ("nvenc", false), ("vaapi", true)] {
            let caps = PictureCapabilities::new(api, held);
            let receipt = json!(caps);
            let missing = repeat.picture_refusal(2, caps, None).unwrap().unwrap();
            assert_eq!(missing["picture_refusal_v1"], "missing_predecessor");
            assert!(repeat.picture_refusal(2, caps, Some(Retained::Surface)).unwrap().is_none());
            let planar = repeat.picture_refusal(2, caps, Some(Retained::Planar)).unwrap();
            let refused = patch.picture_refusal(2, caps, Some(Retained::Planar)).unwrap().unwrap();
            if matches!(api, "amf" | "qsv") {
                assert!(planar.is_none());
                assert_eq!(refused["picture_refusal_v1"], "surface_required");
            } else {
                assert_eq!(planar.unwrap()["picture_refusal_v1"], receipt["planar_repeat"]["reason"]);
                assert_eq!(refused["picture_refusal_v1"], receipt["surface_patch"]["reason"]);
            }
        }
    }

    #[test]
    fn late_picture_controls_refuse_the_exact_input_on_all_transports() {
        let caps = PictureCapabilities::new("qsv", false);
        let plane = json!({"offset":0, "len":64, "stride":8, "size":[8,8]});
        for mut raw in [
            json!({"op":"encode.frame","planes":[plane,plane,plane]}),
            json!({"op":"encode.surface","layout":"p010le"}),
            json!({"op":"encode.repeat_surface","previous":16}),
            json!({"op":"encode.surface_patch","previous":16,"spans":[[0,8]]}),
        ] {
            raw["job"] = json!(31);
            raw["frame"] = json!(17);
            raw["slot"] = json!(1);
            let parse = |value: &Value| request(&mut io::Cursor::new(format!("{value}\n"))).unwrap().unwrap();
            assert!(parse(&raw).picture_refusal(17, caps, Some(Retained::Surface)).unwrap().is_none());
            for (name, value) in [("roi", json!([{"delta":-1}])), ("roi", Value::Null), ("qp_map", json!([])), ("picture_qp", json!(false))] {
                let mut controlled = raw.clone();
                controlled[name] = value;
                let req = parse(&controlled);
                assert!(req.picture_refusal(16, caps, Some(Retained::Surface)).is_err());
                let reply = req.picture_refusal(17, caps, Some(Retained::Surface)).unwrap().unwrap();
                assert_eq!(reply["picture_refusal_v1"], "no_regional_readback");
                assert_eq!(reply["op"], "error");
                assert_eq!(reply["code"], "unsupported");
                assert_eq!(reply["job"], raw["job"]);
                assert_eq!(reply["frame"], raw["frame"]);
                assert!(reply.get("packets").is_none());
            }
            raw["unknown"] = json!(1);
            assert!(serde_json::from_value::<Request>(raw).is_err());
        }
    }

    #[test]
    fn only_the_exact_retired_prefix_can_overlap_frame_slots_on_drain() {
        for (depth, profile) in [(8, "main"), (10, "main10")] {
            let input = 3840u64 * 2160 * 3 / 2 * if depth == 10 { 2 } else { 1 };
            let output = input / 4;
            let step = input + output;
            let mut plan: Open = serde_json::from_value(json!({
                "job":1,"device":"qsv","codec":"hevc","profile":profile,"bit_depth":depth,
                "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":25000,"keyint":60,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                "slots":[
                    {"in":{"offset":0,"len":input},"out":{"offset":input,"len":output}},
                    {"in":{"offset":step,"len":input},"out":{"offset":step+input,"len":output}}
                ]
            }))
            .unwrap();
            let end = plan.validate("qsv", 2 * step).unwrap();
            let len = (DELAY + 1) * output;
            let prefix = Region { offset: 0, len };
            assert_eq!(plan.flush_reuse_bytes(), Some(len));
            assert!(plan.check_flush(prefix, end, end).is_ok());
            assert!(plan.check_flush(Region { offset: end, len }, end, end + len).is_ok());
            assert!(plan.check_flush(prefix, end, end - 1).is_err());
            assert!(plan.check_flush(Region { offset: 1, len }, end, end).is_err());
            for wrong in [len - 1, len + 1, u64::MAX] {
                assert!(plan.check_flush(Region { offset: 0, len: wrong }, end, end).is_err());
            }
            // Larger output reservations need the entire extra suffix.
            let mut extended = plan.clone();
            let mut at = 0;
            for slot in &mut extended.slots {
                slot.input.offset = at;
                slot.out.offset = at + input;
                slot.out.len = input / 2;
                at = slot.out.offset + slot.out.len;
            }
            let larger = Region { offset: 0, len: extended.flush_reuse_bytes().unwrap() };
            assert!(larger.len > at);
            let used = extended.validate("qsv", at).unwrap();
            assert!(extended.check_flush(larger, used, larger.len - 1).is_err());
            assert!(extended.check_flush(larger, used, larger.len).is_ok());

            plan.slots[1].out.offset += 64;
            let padded = plan.validate("qsv", end + 64).unwrap();
            assert!(plan.check_flush(prefix, padded, padded).is_err());
        }
    }

    #[test]
    fn mf_never_downgrades_deep_or_fixed_qp_and_accepts_even_uhd() {
        let mut plan: Open = serde_json::from_value(json!({
            "job":1,"device":"mf","codec":"hevc","profile":"main",
            "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":25000,"keyint":60,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":12441600},"out":{"offset":12441600,"len":4096}}]
        }))
        .unwrap();
        assert!(plan.validate("mf", MAX_FILE).is_ok());
        plan.bitrate_kbps = 0;
        plan.hevc_cqp = Some(24);
        assert!(plan.validate("mf", MAX_FILE).is_err());
        plan.hevc_cqp = None;
        plan.bitrate_kbps = 25000;
        plan.width -= 1;
        plan.slots[0].input.len = plan.picture_len();
        assert!(plan.validate("mf", MAX_FILE).is_err());
        plan.width += 1;
        plan.profile = Profile::Main10;
        plan.bit_depth = 10;
        plan.slots[0].input.len = plan.picture_len();
        plan.slots[0].out.offset = plan.picture_len();
        assert!(plan.validate("mf", MAX_FILE).is_err());
        plan.device = "qsv".into();
        assert!(plan.validate("qsv", MAX_FILE).is_ok());
    }

    #[test]
    fn main10_requires_explicit_depth_and_byte_strides() {
        let mut plan: Open = serde_json::from_value(json!({
            "job":1,"device":"vaapi","codec":"hevc","profile":"main10","bit_depth":10,
            "width":128,"height":128,"rate":[30000,1001],"bitrate_kbps":1000,"keyint":30,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":49152},"out":{"offset":49152,"len":4096}}]
        }))
        .unwrap();
        let mut planes = [
            Plane { offset: 0, stride: 256, size: [128, 128], len: 32768 },
            Plane { offset: 32768, stride: 128, size: [64, 64], len: 8192 },
            Plane { offset: 40960, stride: 128, size: [64, 64], len: 8192 },
        ];
        assert!(plan.validate("vaapi", 53248).is_ok());
        plan.hevc_cqp = Some(24);
        assert!(plan.validate("vaapi", 53248).is_err());
        plan.bitrate_kbps = 0;
        assert!(plan.validate("vaapi", 53248).is_ok());
        plan.hevc_cqp = Some(52);
        assert!(plan.validate("vaapi", 53248).is_err());
        plan.hevc_cqp = None;
        plan.bitrate_kbps = 1000;
        assert!(plan.slot(0, &planes).is_ok());
        let picture = Picture::black(&plan);
        assert_eq!(&picture.bytes[32766..32772], &[0, 16, 0, 128, 0, 128]);
        planes[1].stride /= 2;
        assert!(plan.slot(0, &planes).is_err());
        plan.profile = Profile::Main;
        assert!(plan.validate("vaapi", 53248).is_err());
        plan.profile = Profile::Main10;
        plan.bit_depth = 8;
        plan.slots[0].input.len /= 2;
        assert!(plan.validate("vaapi", 53248).is_err());
    }
}
