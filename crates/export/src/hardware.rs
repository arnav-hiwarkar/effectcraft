//! H.264 on video hardware through a hook the app implements: this crate builds for the web and
//! starts no processes itself.

use std::collections::BTreeSet;

use craft_media::isobmff::{AvcConfig, SampleEntry};
use effectcraft_project::render_queue::OutputFormat;
use effectcraft_time::FrameRate;

use crate::encode::{Codes, Packet, VideoEncoder, Yuv420, keyint, tag_nclx_limited};
use crate::{Cx, ExportError, Result};

/// 8-bit 4:2:0 H.264 High, limited range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareRequest {
    pub width: u32,
    pub height: u32,
    /// Numerator and denominator; packet times are in 1 / `rate[0]` seconds.
    pub rate: [u32; 2],
    pub bitrate_kbps: u32,
    pub keyint: u32,
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

/// `pts` and `dts` are in 1 / `rate[0]` seconds. The first packet's `pts - dts` must be
/// [`HardwareJob::delay`] frames (`delay * rate[1]`): the movie starts that far in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwarePacket {
    /// One MP4 sample: length-prefixed NAL units.
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

pub enum HardwareOffer {
    Job(Box<dyn HardwareJob>),
    /// The built-in encoder runs instead, and the render log says why.
    Declined(String),
}

/// A decline falls back to software; an `Err` fails the export, never a silent switch.
pub trait HardwareVideo: Send + Sync {
    fn open(&self, request: &HardwareRequest) -> Result<HardwareOffer>;
}

pub trait HardwareJob: Send {
    /// For the render log, e.g. "VA-API (Intel Iris Xe Graphics), helper 0.1.0".
    fn description(&self) -> String;
    fn codec_config(&self) -> Vec<u8>;
    /// Frames the encoder holds back (B-frame reordering). Read once, when the job is opened.
    fn delay(&self) -> u32;
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()>;
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>>;
    fn finish(&mut self) -> Result<Vec<HardwarePacket>>;
    /// Also called after a failed `finish`, and possibly twice: it must be harmless then.
    fn cancel(&mut self);
}

pub(crate) fn note_format(cx: &Cx) {
    let format = cx.output.format;
    if cx.options.hardware.is_some() && format != OutputFormat::H264 {
        cx.note_hardware(Err(format!("hardware encoding is for H.264 only, not {}", format.label())));
    }
}

pub(crate) fn open(cx: &Cx, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<Option<HardwareH264>> {
    let Some(hook) = cx.options.hardware else { return Ok(None) };
    let (Ok(num), Ok(den)) = (u32::try_from(rate.num), u32::try_from(rate.den)) else {
        return Err(ExportError::Unsupported("the frame rate is too large for hardware encoding".into()));
    };
    let request = HardwareRequest {
        width: w,
        height: h,
        rate: [num, den],
        bitrate_kbps: cx.output.bitrate_kbps.max(100),
        keyint: keyint(rate),
        primaries: codes.primaries,
        transfer: codes.transfer,
        matrix: codes.matrix,
    };
    match hook.open(&request)? {
        HardwareOffer::Declined(why) => {
            cx.note_hardware(Err(why));
            Ok(None)
        }
        HardwareOffer::Job(job) => {
            cx.note_hardware(Ok(job.description()));
            HardwareH264::new(job, w, h, rate, codes).map(Some)
        }
    }
}

pub(crate) struct HardwareH264 {
    job: Box<dyn HardwareJob>,
    config: AvcConfig,
    w: u32,
    h: u32,
    codes: Codes,
    timeline: Timeline,
    finished: bool,
}

const MAX_DELAY: u32 = 64;
const REORDER_WINDOW: u64 = 256;

struct Timeline {
    den: i64,
    delay: u32,
    submitted: u64,
    emitted: u64,
    presented_below: u64,
    presented_ahead: BTreeSet<u64>,
}

impl Timeline {
    fn new(rate: FrameRate, delay: u32) -> Timeline {
        Timeline { den: rate.den, delay, submitted: 0, emitted: 0, presented_below: 0, presented_ahead: BTreeSet::new() }
    }

    fn submitted(&mut self) {
        self.submitted += 1;
    }

    fn media_start(&self) -> Option<i64> {
        (self.delay > 0).then(|| i64::from(self.delay) * self.den)
    }

    fn sample(&mut self, p: HardwarePacket) -> Result<Packet> {
        let k = self.emitted;
        let bad = |what: String| ExportError::Encode(format!("the hardware encoder's frame {k} in decode order {what}"));
        if p.data.is_empty() {
            return Err(bad("is empty".into()));
        }
        if k == 0 && !(p.key && p.pts == 0) {
            return Err(bad(format!("is not a key frame at time 0 (pts {}, key {})", p.pts, p.key)));
        }
        let dts = i64::try_from(k).ok().and_then(|k| k.checked_sub(i64::from(self.delay))).and_then(|f| f.checked_mul(self.den));
        if dts != Some(p.dts) {
            return Err(bad(format!(
                "has dts {}, but with a delay of {} frames it must be {}; pts - dts must be the delay at the first frame",
                p.dts,
                self.delay,
                dts.map_or_else(|| "out of range".into(), |d| d.to_string())
            )));
        }
        let index = (p.pts.checked_rem(self.den) == Some(0)).then(|| p.pts.checked_div(self.den)).flatten().and_then(|i| u64::try_from(i).ok());
        let Some(index) = index.filter(|&i| i < self.submitted) else {
            return Err(bad(format!("has pts {}, which is not the time of a frame it was given ({} so far)", p.pts, self.submitted)));
        };
        if index < self.presented_below || self.presented_ahead.contains(&index) {
            return Err(bad(format!("repeats frame {index}")));
        }
        if index - self.presented_below >= REORDER_WINDOW {
            return Err(bad(format!("is frame {index}, but frame {} has still not come back", self.presented_below)));
        }
        let cto = p.pts.checked_sub(p.dts).and_then(|d| i32::try_from(d).ok());
        let cto = cto.ok_or_else(|| bad(format!("has a time out of range (pts {}, dts {})", p.pts, p.dts)))?;
        self.presented_ahead.insert(index);
        while self.presented_ahead.remove(&self.presented_below) {
            self.presented_below += 1;
        }
        self.emitted += 1;
        Ok(Packet { data: p.data, key: p.key, cto })
    }

    fn finish(&self) -> Result<()> {
        if self.emitted == self.submitted {
            return Ok(());
        }
        Err(ExportError::Encode(format!(
            "the hardware encoder was given {} frames but returned {}; frame {} is missing",
            self.submitted, self.emitted, self.presented_below
        )))
    }
}

impl HardwareH264 {
    fn new(mut job: Box<dyn HardwareJob>, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<HardwareH264> {
        let config = match checked_config(&job.codec_config()) {
            Ok(config) => config,
            Err(e) => {
                job.cancel();
                return Err(ExportError::Encode(format!("the hardware encoder's codec configuration is invalid: {e}")));
            }
        };
        let delay = job.delay();
        if delay > MAX_DELAY {
            job.cancel();
            return Err(ExportError::Encode(format!("the hardware encoder reported a delay of {delay} frames; at most {MAX_DELAY} are allowed")));
        }
        Ok(HardwareH264 { job, config, w, h, codes, timeline: Timeline::new(rate, delay), finished: false })
    }

    fn packets(&mut self, ps: Vec<HardwarePacket>) -> Result<Vec<Packet>> {
        ps.into_iter().map(|p| self.timeline.sample(p)).collect()
    }
}

fn checked_config(avcc: &[u8]) -> std::result::Result<AvcConfig, String> {
    let config = AvcConfig::parse(avcc).map_err(|e| e.to_string())?;
    if config.length_size != 4 {
        return Err(format!("its NAL lengths are {} bytes, not 4", config.length_size));
    }
    if config.sps.is_empty() || config.pps.is_empty() {
        return Err(format!("it has {} SPS and {} PPS; it needs at least one of each", config.sps.len(), config.pps.len()));
    }
    Ok(config)
}

impl VideoEncoder for HardwareH264 {
    fn sample_entry(&self) -> SampleEntry {
        let mut entry = SampleEntry::avc(self.config.clone(), self.w as u16, self.h as u16);
        tag_nclx_limited(&mut entry, self.codes);
        entry
    }
    fn encode(&mut self, _rgba: &[u8], _index: u64) -> Result<Vec<Packet>> {
        Err(ExportError::Unsupported("the hardware encoder takes 4:2:0 frames".into()))
    }
    fn takes_yuv420(&self) -> bool {
        true
    }
    fn encode_yuv420(&mut self, p: &Yuv420, _index: u64) -> Result<Vec<Packet>> {
        let (y, u, v) = p.slices(self.w as usize, self.h as usize);
        self.job.submit(y, u, v)?;
        self.timeline.submitted();
        let ps = self.job.take_packets()?;
        self.packets(ps)
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        let ps = self.job.finish()?;
        self.finished = true;
        let out = self.packets(ps)?;
        self.timeline.finish()?;
        Ok(out)
    }
    fn media_start(&self) -> Option<i64> {
        self.timeline.media_start()
    }
}

impl Drop for HardwareH264 {
    fn drop(&mut self) {
        if !self.finished {
            self.job.cancel();
        }
    }
}
