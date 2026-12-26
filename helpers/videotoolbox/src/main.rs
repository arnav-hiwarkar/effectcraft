//! PROTOTYPE: a video helper (`docs/video-helper-protocol.md`, version 1) that encodes H.264 and
//! HEVC on a Mac's video hardware through VideoToolbox.
//!
//! EffectCraft starts this separately supplied helper only by explicit request.
//!
//! ```text
//! cargo build --release                                   (in this folder)
//! cargo run --release -p effectcraft-host --example hardware_export -- \
//!     helpers/videotoolbox/target/release/effectcraft-helper-videotoolbox \
//!     project.ecproj "Comp 1" out.mp4 hevc 15000          (in the repository)
//! ```
//!
//! All `unsafe` code is in `vt`. A picture is copied out of the exchange file before its reply, so
//! its slot is free again although VideoToolbox still works on it.

#[cfg(any(target_os = "macos", test))]
mod rate;
#[cfg(target_os = "macos")]
mod vt;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this video helper is for macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = helper::run() {
        eprintln!("video helper: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
mod helper {
    use std::collections::VecDeque;
    use std::fs::File;
    use std::io::{BufRead, Read, Seek, SeekFrom, Write};

    use serde_json::{Value, json};

    use crate::rate::{Launch, MAX_SIDE, Match, Target, VtCodec, VtConfig};
    use crate::vt::{MAX_PENDING, ParamSets, VtEncoder, VtPacket};

    /// What every protocol line starts with.
    const MAGIC: &str = "@ec-helper ";

    #[derive(Clone, Copy)]
    struct Region {
        offset: u64,
        len: u64,
    }

    struct Job {
        id: u64,
        encoder: VtEncoder,
        config: VtConfig,
        /// The codec configuration EffectCraft was told.
        record: Vec<u8>,
        slots: Vec<Region>,
        ready: VecDeque<VtPacket>,
        guard: Option<Match>,
        frames: u64,
        video_bytes: u64,
        /// It reported an error: only `cancel` is answered now.
        failed: bool,
    }

    /// The code and message of an `error` reply.
    type Refusal = (&'static str, String);

    fn encoder_error(e: impl ToString) -> Refusal {
        ("encoder", e.to_string())
    }

    fn say(reply: &Value) -> Result<(), String> {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{MAGIC}{reply}").and_then(|()| out.flush()).map_err(|e| e.to_string())
    }

    fn number(v: &Value, key: &str) -> Result<u64, String> {
        v[key].as_u64().ok_or_else(|| format!("{key} is missing"))
    }

    fn region(v: &Value) -> Result<Region, String> {
        Ok(Region { offset: number(v, "offset")?, len: number(v, "len")? })
    }

    /// Requests come from EffectCraft; one that does not fit the protocol ends the helper.
    pub fn run() -> Result<(), String> {
        // Probe only the requested mode. Ordinary clients incur no quality probe or settings.
        let mut mode = None;
        for arg in std::env::args_os().skip(1) {
            let arg = arg.to_str().ok_or("invalid helper argument")?;
            if arg == "--effectcraft-helper" {
                continue;
            }
            if mode.replace(Launch::parse(arg)?).is_some() {
                return Err("multiple VT rate settings".into());
            }
        }
        let mode = mode.unwrap_or(Launch::Legacy(None));
        let (mut file, mut job) = (None::<File>, None::<Job>);
        for line in std::io::stdin().lock().lines() {
            let request: Value = serde_json::from_str(&line.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let op = request["op"].as_str().unwrap_or_default();
            match op {
                "hello" => {
                    let path = request["frames"].as_str().ok_or("no exchange file")?;
                    file = Some(File::options().read(true).write(true).open(path).map_err(|e| e.to_string())?);
                    say(&hello(mode))?;
                }
                "encode.open" => {
                    let id = number(&request, "job")?;
                    match open(id, &request, mode) {
                        Ok(new) => {
                            let mut reply = json!({
                                "op": "encode.opened", "job": id, "codec_config": base64(&new.record),
                                "delay": MAX_PENDING, "reorder": 0, "hardware": new.encoder.uses_hardware(),
                            });
                            if let Target::QualityPermille(q) = new.config.target {
                                reply["vt_quality_permille"] = json!(q);
                            }
                            let mut receipt = new.config.receipt();
                            if let Some(guard) = new.guard {
                                receipt["frames"] = json!(guard.frames);
                                receipt["match_video_bytes"] = json!(guard.bytes);
                            }
                            reply["vt_rate_v1"] = receipt;
                            say(&reply)?;
                            job = Some(new);
                        }
                        Err((code, message)) => say(&json!({"op": "error", "job": id, "code": code, "message": message}))?,
                    }
                }
                "encode.frame" | "encode.flush" => {
                    let file = file.as_mut().ok_or("no exchange file")?;
                    let id = number(&request, "job")?;
                    let job = job.as_mut().filter(|j| j.id == id).ok_or("no such job")?;
                    if job.failed {
                        continue;
                    }
                    let frame = if op == "encode.frame" { Some(number(&request, "frame")?) } else { None };
                    let done = match frame {
                        Some(frame) => encode(job, file, frame, &request),
                        None => flush(job, file, &request),
                    };
                    match done {
                        Ok(packets) => {
                            say(&json!({"op": "encode.packets", "job": id, "frame": frame, "packets": packets}))?;
                            if frame.is_none() {
                                say(&json!({"op": "encode.flushed", "job": id, "vt_frames": job.frames, "vt_video_bytes": job.video_bytes}))?;
                            }
                        }
                        Err((code, message)) => {
                            job.failed = true;
                            let mut reply = json!({"op": "error", "job": id, "code": code, "message": message});
                            if let Some(frame) = frame {
                                reply["frame"] = json!(frame);
                            }
                            say(&reply)?;
                        }
                    }
                }
                "cancel" => {
                    let id = number(&request, "job")?;
                    // (ends the session: nothing touches the job's regions after the reply)
                    job = None;
                    say(&json!({"op": "cancelled", "job": id}))?;
                }
                "encode.close" => job = None,
                "shutdown" => break,
                "describe" => say(&json!({"op": "effects", "effects": []}))?,
                other => return Err(format!("unknown request {other}")),
            }
        }
        Ok(())
    }

    /// Codecs that open a hardware session on this machine, not a list of what might.
    fn hello(mode: Launch) -> Value {
        let mut encode = vec![];
        for codec in [VtCodec::H264, VtCodec::Hevc] {
            let Some(probe) = mode.probe(codec) else { continue };
            let (name, profile) = codec.names();
            let size = [probe.width, probe.height];
            let (min, max) = match mode {
                Launch::Legacy(_) => ([64, 64], [MAX_SIDE, MAX_SIDE]),
                Launch::Exact(..) => (size, size),
            };
            match VtEncoder::new(probe) {
                Ok(_) => encode.push(json!({
                    "codec": name, "profiles": [profile], "bit_depths": [8], "min_size": min,
                    "max_size": max, "rate_control": [probe.target.mode()],
                })),
                Err(e) => eprintln!("no hardware {name}: {e}"),
            }
        }
        let devices = if encode.is_empty() {
            json!([])
        } else {
            let system = std::process::Command::new("/usr/bin/sw_vers").arg("-productVersion").output();
            let system = system.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            json!([{"id": "videotoolbox:0", "name": "Apple video encoder", "api": "VideoToolbox", "driver": format!("macOS {system}"), "encode": encode, "decode": []}])
        };
        json!({
            "op": "hello", "version": 1, "name": "VideoToolbox (prototype)", "helper_version": env!("CARGO_PKG_VERSION"), "loads": [],
            "video": {"version": 1, "app_min": "0.27.0", "devices": devices},
        })
    }

    fn open(id: u64, r: &Value, mode: Launch) -> Result<Job, Refusal> {
        let unsupported = |why: String| ("unsupported", why);
        if r["device"] != "videotoolbox:0" {
            return Err(unsupported("unknown VideoToolbox device".into()));
        }
        let (config, guard) = mode.open(r).map_err(unsupported)?;
        let codec = config.codec;
        let c = &r["colour"];
        if [&c["primaries"], &c["transfer"], &c["matrix"]].iter().any(|v| **v != 1) || c["range"] != "limited" {
            return Err(unsupported("only limited-range Rec. 709".into()));
        }
        let slots = r["slots"].as_array().ok_or_else(|| unsupported("slots are missing".into()))?;
        let slots = slots.iter().map(|s| region(&s["out"])).collect::<Result<_, _>>().map_err(unsupported)?;
        // The configuration comes with the first compressed frame and EffectCraft needs it now: a
        // session of its own encodes one grey picture. The real first frame is compared with it.
        let mut trial = VtEncoder::new(config).map_err(unsupported)?;
        let (w, h) = (config.width as usize, config.height as usize);
        let (y, c) = (vec![126u8; w * h], vec![128u8; w * h / 4]);
        trial.encode(0, &y, &c, &c).map_err(unsupported)?;
        let record = record(codec, trial.parameter_sets()).map_err(unsupported)?;
        drop(trial);
        let encoder = VtEncoder::new(config).map_err(unsupported)?;
        Ok(Job { id, encoder, config, record, slots, ready: VecDeque::new(), guard, frames: 0, video_bytes: 0, failed: false })
    }

    /// The `avcC` or `hvcC` record.
    fn record(codec: VtCodec, sets: Option<ParamSets>) -> Result<Vec<u8>, String> {
        let sets = sets.ok_or("VideoToolbox gave no parameter sets")?;
        if codec == VtCodec::Hevc {
            return sets.hvcc.ok_or_else(|| "VideoToolbox gave no hvcC record".into());
        }
        let ([sps], [pps]) = (&sets.sps[..], &sets.pps[..]) else { return Err("more than one parameter set".into()) };
        let &[_, profile, compatibility, level, ..] = &sps[..] else { return Err("the SPS is too short".into()) };
        let mut out = vec![1, profile, compatibility, level, 0xff, 0xe1];
        for (i, set) in [sps, pps].into_iter().enumerate() {
            if i == 1 {
                out.push(1);
            }
            out.extend(u16::try_from(set.len()).map_err(|e| e.to_string())?.to_be_bytes());
            out.extend(set);
        }
        // (High profile: 4:2:0, 8 and 8 bits, no SPS extensions)
        out.extend([0xfd, 0xf8, 0xf8, 0]);
        Ok(out)
    }

    fn encode(job: &mut Job, file: &mut File, frame: u64, r: &Value) -> Result<Vec<Value>, Refusal> {
        let (w, h) = (job.config.width as usize, job.config.height as usize);
        if r["planes"].as_array().is_none_or(|planes| planes.len() != 3) {
            return Err(encoder_error("expected three planar 8-bit inputs"));
        }
        let mut planes = [vec![], vec![], vec![]];
        for (i, out) in planes.iter_mut().enumerate() {
            let (pw, ph) = if i == 0 { (w, h) } else { (w / 2, h / 2) };
            let p = &r["planes"][i];
            let (at, stride) = (number(p, "offset").map_err(encoder_error)?, number(p, "stride").map_err(encoder_error)?);
            if stride != pw as u64 || p["size"] != json!([pw, ph]) || p["len"].as_u64() != Some((pw * ph) as u64) {
                return Err(encoder_error("expected tightly packed 8-bit 4:2:0 planes at the negotiated size"));
            }
            out.resize(pw * ph, 0);
            file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(out)).map_err(encoder_error)?;
        }
        let [y, u, v] = &planes;
        let packets = job.encoder.encode(frame, y, u, v).map_err(encoder_error)?;
        if frame == 0 && record(job.config.codec, job.encoder.parameter_sets()).map_err(encoder_error)? != job.record {
            return Err(encoder_error("the first frame came with another codec configuration than announced"));
        }
        job.ready.extend(packets);
        let slot = usize::try_from(number(r, "slot").map_err(encoder_error)?).ok().and_then(|s| job.slots.get(s)).copied();
        let written = write(job, file, slot.ok_or_else(|| encoder_error("no such slot"))?)?;
        // What did not fit waits for the next slot, but never more than the flush has room for.
        if job.ready.len() as u64 + job.encoder.pending() > MAX_PENDING {
            return Err(("packet_too_large", "the compressed frames do not fit their slot".into()));
        }
        Ok(written)
    }

    fn flush(job: &mut Job, file: &mut File, r: &Value) -> Result<Vec<Value>, Refusal> {
        job.ready.extend(job.encoder.flush().map_err(encoder_error)?);
        let written = write(job, file, region(&r["out"]).map_err(encoder_error)?)?;
        if !job.ready.is_empty() {
            return Err(("packet_too_large", "the last compressed frames do not fit".into()));
        }
        if let Some(guard) = job.guard {
            guard.validate(job.frames, job.video_bytes).map_err(encoder_error)?;
        }
        Ok(written)
    }

    /// Write the packets that fit `out`, in order.
    fn write(job: &mut Job, file: &mut File, out: Region) -> Result<Vec<Value>, Refusal> {
        file.seek(SeekFrom::Start(out.offset)).map_err(encoder_error)?;
        let (mut at, mut packets) = (0, vec![]);
        while let Some(p) = job.ready.pop_front_if(|p| p.data.len() as u64 <= out.len - at) {
            file.write_all(&p.data).map_err(encoder_error)?;
            packets.push(json!({"offset": at, "len": p.data.len(), "pts": p.pts, "dts": p.dts, "key": p.key}));
            // Count once on delivery, including spillover and the delayed tail.
            // The grey trial and codec configuration never enter this queue.
            job.frames = job.frames.checked_add(1).ok_or_else(|| encoder_error("frame count overflow"))?;
            job.video_bytes = job.video_bytes.checked_add(p.data.len() as u64).ok_or_else(|| encoder_error("video size overflow"))?;
            at += p.data.len() as u64;
        }
        Ok(packets)
    }

    fn base64(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for c in bytes.chunks(3) {
            let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
            for i in 0..4 {
                text.push(if i <= c.len() { char::from(DIGITS[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
            }
        }
        text
    }
}
