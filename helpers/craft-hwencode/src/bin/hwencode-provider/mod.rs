mod avc;
mod encoder;
mod packets;

use std::fs::File;
use std::io::{self, BufRead, Read, Result, Write};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use craft_hwencode::{Codec, Colour, Profile, Range};
use serde::Deserialize;
use serde_json::{Value, json};

use avc::Headers;
use encoder::{Encoder, Install};

const PREROLL: u64 = 8;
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

#[derive(Deserialize)]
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    job: u64,
    device: String,
    codec: Codec,
    profile: Profile,
    width: u32,
    height: u32,
    rate: [u32; 2],
    bitrate_kbps: u32,
    keyint: u32,
    colour: Colour,
    slots: Vec<Slot>,
}

impl Open {
    fn validate(&self, api: &str, len: u64) -> Result<u64> {
        let [n, d] = self.rate;
        let colour = Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited };
        if self.device != api || self.codec != Codec::H264 || self.profile != Profile::High || self.colour != colour
            || !(128..=4096).contains(&self.width) || !(128..=2160).contains(&self.height)
            || !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2)
            || !(1..=1_000_000).contains(&n) || !(1..=1_000_000).contains(&d) || n > 240 * d || n < d
            || !(1..=500_000).contains(&self.bitrate_kbps) || !(1..=10_000).contains(&self.keyint)
            || !(1..=8).contains(&self.slots.len())
        {
            return Err(invalid("unsupported device, format, rate or slot count"));
        }
        let mut end = 0;
        for slot in &self.slots {
            if slot.input.len != self.picture_len() {
                return Err(invalid("expected packed I420"));
            }
            end = slot.input.end(end, len)?;
            end = slot.out.end(end, len)?;
        }
        Ok(end)
    }

    fn picture_len(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 3 / 2
    }

    fn slot(&self, index: usize, planes: &[Plane; 3]) -> Result<&Slot> {
        let slot = self.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
        let mut at = slot.input.offset;
        for (p, div) in planes.iter().zip([1, 2, 2]) {
            let (w, h) = (self.width / div, self.height / div);
            if p.offset != at || p.stride != w || p.size != [w, h] || p.len != u64::from(w) * u64::from(h) {
                return Err(invalid("invalid I420 plane layout"));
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
    Frame { job: u64, frame: u64, slot: usize, planes: [Plane; 3] },
    #[serde(rename = "encode.flush")]
    Flush { job: u64, out: Region },
    #[serde(rename = "cancel")]
    Cancel { job: u64 },
    #[serde(rename = "encode.close")]
    Close { job: u64 },
    #[serde(rename = "shutdown")]
    Shutdown,
}

struct Job {
    plan: Open,
    end: u64,
    encoder: Encoder,
    headers: Headers,
    scratch: Vec<u8>,
    sent: u64,
    // Counts probe packets too. Movie timestamps start at the next IDR.
    received: u64,
    last_key: u64,
    bytes: u64,
}

impl Job {
    fn open(install: &Install, plan: Open, file: &File) -> Result<Self> {
        let end = plan.validate(install.api, file.metadata()?.len())?;
        let by = Instant::now() + Duration::from_secs(15);
        let mut encoder = Encoder::start(install, &plan)?;
        let mut scratch = vec![128; plan.picture_len() as usize];
        scratch[..(plan.width * plan.height) as usize].fill(16);
        for _ in 0..PREROLL {
            scratch = encoder.write(scratch, by)?;
        }
        let mut headers = Headers::default();
        let first = headers.sample(&encoder.packet(by)?, [plan.width, plan.height])?;
        if !first.key {
            return Err(invalid("probe did not start on IDR"));
        }
        encoder.active()?;
        Ok(Self { plan, end, encoder, headers, scratch, sent: 0, received: 1, last_key: 0, bytes: 0 })
    }

    fn frame(&mut self, file: &File, frame: u64, slot: usize, planes: &[Plane; 3]) -> Result<Vec<Value>> {
        if frame != self.sent || frame >= i64::MAX as u64 / u64::from(self.plan.rate[1]) {
            return Err(invalid("invalid input frame number"));
        }
        let slot = self.plan.slot(slot, planes)?;
        let out = slot.out;
        let by = Instant::now() + Duration::from_secs(20);
        file.read_exact_at(&mut self.scratch, slot.input.offset)?;
        self.scratch = self.encoder.write(std::mem::take(&mut self.scratch), by)?;
        self.sent += 1;
        // A write acknowledgement frees the host slot. Do not wait for a
        // packet until the declared delay would otherwise be exceeded.
        let due = self.sent.saturating_sub(DELAY);
        if due == 0 {
            return Ok(vec![]);
        }
        self.deliver(file, out, due, by)
    }

    fn flush(&mut self, file: &File, out: Region) -> Result<Vec<Value>> {
        out.end(self.end, file.metadata()?.len())?;
        let by = Instant::now() + Duration::from_secs(20);
        self.encoder.close_input(by)?;
        let batch = self.deliver(file, out, self.sent, by)?;
        self.encoder.finish(by)?;
        Ok(batch)
    }

    fn deliver(&mut self, file: &File, out: Region, due: u64, by: Instant) -> Result<Vec<Value>> {
        let mut batch = Vec::new();
        let mut offset = 0u64;
        while self.received < PREROLL + due {
            let packet = self.encoder.packet(by)?;
            let sample = self.headers.sample(&packet, [self.plan.width, self.plan.height])?;
            let index = self.received;
            self.received += 1;
            let Some(frame) = index.checked_sub(PREROLL) else { continue };
            if sample.key {
                self.last_key = frame;
            } else if frame == 0 || frame - self.last_key >= u64::from(self.plan.keyint) {
                return Err(invalid("missing required IDR"));
            }
            let len = sample.data.len() as u64;
            if len > out.len - offset {
                return Err(io::Error::new(io::ErrorKind::FileTooLarge, "sample exceeds exchange region"));
            }
            file.write_all_at(&sample.data, out.offset + offset)?;
            let pts = frame * u64::from(self.plan.rate[1]);
            batch.push(json!({"offset":offset,"len":len,"pts":pts,"dts":pts,"key":sample.key}));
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

fn hello(api: &str) -> Result<()> {
    say(json!({
        "op":"hello", "version":1, "name":"External H.264 provider",
        "helper_version":env!("CARGO_PKG_VERSION"), "loads":[],
        "video":{"version":1, "app_min":"0.25.0", "devices":[{
            "id":api, "name":api, "api":api, "driver":"operator installation",
            "encode":[{"codec":"h264","profiles":["high"],"bit_depths":[8],
                "min_size":[128,128],"max_size":[4096,2160],"rate_control":["bitrate"]}],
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

pub fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--effectcraft-helper")) || args.next().is_some() {
        return Err(invalid("expected --effectcraft-helper"));
    }
    let install = Install::load()?;
    let mut input = io::stdin().lock();
    let Some(Request::Hello { version: 1, video: 1, frames }) = request(&mut input)? else {
        return Err(invalid("expected video helper v1 hello"));
    };
    let file = File::options().read(true).write(true).open(frames)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("expected a regular exchange file"));
    }
    hello(install.api)?;
    // One export per process. Keep a failed id until cancellation, ignoring
    // any other already-pipelined frames for that job.
    let mut id = 0;
    let mut active = None;
    let mut ended = false;
    while let Some(req) = request(&mut input)? {
        match req {
            Request::Open(plan) if id == 0 && plan.job != 0 => {
                id = plan.job;
                match Job::open(&install, plan, &file) {
                    Ok(job) => {
                        let config = base64(&job.headers.record()?);
                        say(json!({"op":"encode.opened","job":id,"codec_config":config,
                            "delay":DELAY,"reorder":0,"hardware":true,
                            "provider":install.api,"probe_frames":PREROLL}))?;
                        active = Some(job);
                    }
                    Err(e) => say(json!({"op":"error","job":id,"code":"unsupported","message":e.to_string()}))?,
                }
            }
            Request::Cancel { job } if job == id && id != 0 && !ended => {
                active = None;
                ended = true;
                say(json!({"op":"cancelled","job":id}))?;
            }
            Request::Close { job } if job == id && ended => break,
            Request::Shutdown => break,
            Request::Frame { job, .. } | Request::Flush { job, .. } if job == id && id != 0 && !ended => {
                let Some(j) = active.as_mut() else { continue };
                let (frame, result) = match req {
                    Request::Frame { frame, slot, planes, .. } => (Some(frame), j.frame(&file, frame, slot, &planes)),
                    Request::Flush { out, .. } => (None, j.flush(&file, out)),
                    _ => return Err(invalid("unexpected video operation")),
                };
                match result {
                    Ok(packets) => {
                        say(json!({"op":"encode.packets","job":id,"frame":frame,"packets":packets}))?;
                        if frame.is_none() {
                            say(json!({"op":"encode.flushed","job":id,"frames":j.sent,"video_bytes":j.bytes}))?;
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
}
