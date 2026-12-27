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

#[cfg(any(target_os = "macos", all(test, unix)))]
mod engine;
#[cfg(any(target_os = "macos", test))]
mod lifecycle;
#[cfg(any(target_os = "macos", test))]
mod picture;
#[cfg(any(target_os = "macos", test))]
mod pressure;
#[cfg(any(target_os = "macos", test))]
mod probe;
#[cfg(any(target_os = "macos", test))]
mod queue;
#[cfg(any(target_os = "macos", test))]
mod rate;
#[cfg(any(target_os = "macos", test))]
mod settings;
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
    use std::io::{BufRead, Seek, SeekFrom, Write};

    use serde_json::{Value, json};

    use crate::engine::VideoLease;
    use crate::lifecycle::JobSlot;
    use crate::picture::{Input, Picture};
    use crate::probe::Probes;
    use crate::queue::Queue;
    use crate::rate::{Launch, MAX_SIDE, Match, Target, VtCodec, VtConfig};
    use crate::vt::{ParamSets, VtEncoder, VtPacket};

    /// What every protocol line starts with.
    const MAGIC: &str = "@ec-helper ";

    #[derive(Clone, Copy)]
    struct Region {
        offset: u64,
        len: u64,
    }

    #[derive(Clone, Copy)]
    struct Slot {
        input: Region,
        out: Region,
    }

    struct Job<Encoder = VtEncoder, Packet = VtPacket, Lease = VideoLease> {
        id: u64,
        // Release undelivered packets before session teardown can block on cancellation.
        ready: VecDeque<Packet>,
        encoder: Encoder,
        config: VtConfig,
        surface_offered: bool,
        /// The codec configuration EffectCraft was told.
        record: Vec<u8>,
        slots: Vec<Slot>,
        guard: Option<Match>,
        frames: u64,
        video_bytes: u64,
        // Session::drop completes callbacks and invalidates the encoder
        // before field drop order releases the cross-process lease.
        _lease: Lease,
    }

    impl Job {
        // Read once per boundary. The plan and scalar evidence must agree
        // with this reply's live settings, even after the last sample.
        fn report(&self, mode: Launch, reply: &mut Value, include_plan: bool) -> Result<(), String> {
            let settings = self.encoder.settings()?;
            let bits = settings.reconcile(self.config.target)?;
            reply["vt_settings_v1"] = settings.receipt();
            if !include_plan {
                return Ok(());
            }
            if let Target::QualityPermille(q) = self.config.target {
                reply["vt_quality_permille"] = json!(q);
            }
            if mode.exact_quality().is_some() {
                if !self.encoder.uses_hardware() {
                    return Err("VideoToolbox lost hardware confirmation during quality readback".into());
                }
                reply["vt_quality_f64_bits"] = json!(bits.ok_or("missing exact VT quality evidence")?);
                reply["vt_average_bps"] = json!(0);
                reply["hardware"] = json!(true);
            }
            let mut receipt = self.config.receipt();
            if let Some(guard) = self.guard {
                receipt["frames"] = json!(guard.frames);
                receipt["match_video_bytes"] = json!(guard.bytes);
            }
            reply["vt_rate_v1"] = receipt;
            Ok(())
        }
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
        let depth = std::env::var_os("EFFECTCRAFT_VT_ASYNC_DEPTH");
        let queue = Queue::parse(depth.as_deref().map(|v| v.to_str().ok_or("invalid VT queue depth")).transpose()?)?;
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
        let (mut file, mut job) = (None::<File>, None::<JobSlot<Job>>);
        let mut offered = Probes::default();
        for line in std::io::stdin().lock().lines() {
            let request: Value = serde_json::from_str(&line.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let op = request["op"].as_str().unwrap_or_default();
            match op {
                "hello" if job.is_some() => return Err("session still open".into()),
                "hello" => {
                    let path = request["frames"].as_str().ok_or("no exchange file")?;
                    file = Some(File::options().read(true).write(true).open(path).map_err(|e| e.to_string())?);
                    let (reply, codecs) = hello(mode, queue);
                    offered = codecs;
                    say(&reply)?;
                }
                "encode.open" => {
                    let id = number(&request, "job")?;
                    if job.is_some() {
                        say(&json!({"op":"error", "job":id, "code":"encoder", "message":"VT video engine already reserved"}))?;
                        continue;
                    }
                    match open(id, &request, mode, queue, &mut offered) {
                        Ok(new) => {
                            let hardware = new.encoder.uses_hardware();
                            if !hardware {
                                say(&json!({"op": "error", "job": id, "code": "unsupported",
                                    "message": "VideoToolbox lost hardware confirmation before open"}))?;
                                continue;
                            }
                            let mut reply = json!({
                                "op": "encode.opened", "job": id, "codec_config": base64(&new.record),
                                "delay": new.encoder.delay(), "reorder": 0, "hardware": hardware,
                            });
                            if let Err(message) = new.report(mode, &mut reply, true) {
                                say(&json!({"op":"error", "job":id, "code":"unsupported", "message":message}))?;
                                continue;
                            }
                            say(&reply)?;
                            job = Some(JobSlot::new(id, new));
                        }
                        Err((code, message)) => say(&json!({"op": "error", "job": id, "code": code, "message": message}))?,
                    }
                }
                "encode.frame" | "encode.surface" | "encode.repeat_surface" | "encode.flush" => {
                    let file = file.as_mut().ok_or("no exchange file")?;
                    let id = number(&request, "job")?;
                    let job = job.as_mut().filter(|j| j.id == id).ok_or("no such job")?;
                    let frame = if op == "encode.flush" { None } else { Some(number(&request, "frame")?) };
                    let Some(done) = job.run(|live| match frame {
                        Some(frame) => encode(live, file, frame, &request, mode).map(|packets| (packets, None)),
                        None => flush(live, file, &request, mode).map(|(packets, reply)| (packets, Some(reply))),
                    }) else {
                        continue;
                    };
                    match done {
                        Ok((packets, flushed)) => {
                            say(&json!({"op": "encode.packets", "job": id, "frame": frame, "packets": packets}))?;
                            if let Some(reply) = flushed {
                                say(&reply)?;
                            }
                        }
                        Err((code, message)) => {
                            let mut reply = json!({"op": "error", "job": id, "code": code, "message": message});
                            if let Some(frame) = frame {
                                reply["frame"] = json!(frame);
                            }
                            say(&reply)?;
                        }
                    }
                }
                "cancel" | "encode.close" => {
                    let id = number(&request, "job")?;
                    JobSlot::end(&mut job, id);
                    if op == "cancel" {
                        say(&json!({"op": "cancelled", "job": id}))?;
                    }
                }
                "shutdown" => break,
                "describe" => say(&json!({"op": "effects", "effects": []}))?,
                other => return Err(format!("unknown request {other}")),
            }
        }
        Ok(())
    }

    /// Codecs that open a hardware session on this machine, not a list of what might.
    fn hello(mode: Launch, queue: Queue) -> (Value, Probes) {
        // An idle client must not monopolise the engine between hello
        // and open. The latter can decline if a different export won.
        let (encode, offered) = match VideoLease::acquire() {
            Ok(lease) => probe_codecs(mode, queue, lease),
            Err(why) => {
                eprintln!("{why}");
                (Vec::new(), Probes::default())
            }
        };
        let devices = if encode.is_empty() {
            json!([])
        } else {
            let system = std::process::Command::new("/usr/bin/sw_vers").arg("-productVersion").output();
            let system = system.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            json!([{"id": "videotoolbox:0", "name": "Apple video encoder", "api": "VideoToolbox", "driver": format!("macOS {system}"), "encode": encode, "decode": []}])
        };
        let reply = json!({
            "op": "hello", "version": 1, "name": "VideoToolbox (prototype)", "helper_version": env!("CARGO_PKG_VERSION"), "loads": [],
            "video": {"version": 1, "app_min": "0.27.0", "devices": devices},
        });
        (reply, offered)
    }

    fn probe_codecs(mode: Launch, queue: Queue, _lease: VideoLease) -> (Vec<Value>, Probes) {
        let mut encode = vec![];
        let mut offered = Probes::default();
        let profile = std::env::var("EFFECTCRAFT_VT_PROBE_PROFILE").ok();
        for probe in mode.probes(profile.as_deref()) {
            let codec = probe.codec;
            let (name, profile) = codec.names();
            let size = [probe.width, probe.height];
            let (min, max) = match mode {
                Launch::Legacy(_) => ([64, 64], [MAX_SIDE, MAX_SIDE]),
                Launch::Exact(..) => (size, size),
            };
            match trial_record(probe, queue, mode) {
                Ok(record) => {
                    offered.verified(probe, queue, record);
                    encode.push(json!({
                        "codec": name, "profiles": [profile], "bit_depths": [codec.depth()], "min_size": min,
                        "max_size": max, "rate_control": [probe.target.mode()],
                        "surface_formats": [Picture::from(probe).surface_format()],
                        "repeat_surface": true,
                    }));
                }
                Err(e) => eprintln!("no hardware {name} {profile}: {e}"),
            }
        }
        (encode, offered)
    }

    fn open(id: u64, r: &Value, mode: Launch, queue: Queue, offered: &mut Probes) -> Result<Job, Refusal> {
        let unsupported = |why: String| ("unsupported", why);
        if r["device"] != "videotoolbox:0" {
            return Err(unsupported("unknown VideoToolbox device".into()));
        }
        let (config, guard) = mode.open(r).map_err(unsupported)?;
        let c = &r["colour"];
        if [&c["primaries"], &c["transfer"], &c["matrix"]].iter().any(|v| **v != 1) || c["range"] != "limited" {
            return Err(unsupported("only limited-range Rec. 709".into()));
        }
        let slots = r["slots"].as_array().filter(|s| (1..=8).contains(&s.len())).ok_or_else(|| unsupported("expected one to eight slots".into()))?;
        let mut regions = Vec::new();
        let mut checked = Vec::with_capacity(slots.len());
        for slot in slots {
            let input = region(&slot["in"]).map_err(unsupported)?;
            let out = region(&slot["out"]).map_err(unsupported)?;
            if input.len != Picture::from(config).wire_bytes() as u64 || out.len == 0 {
                return Err(unsupported("slot does not fit the requested planar format".into()));
            }
            for r in [input, out] {
                let end = r.offset.checked_add(r.len).ok_or_else(|| unsupported("slot offset overflow".into()))?;
                if regions.iter().any(|&(start, stop)| r.offset < stop && start < end) {
                    return Err(unsupported("overlapping video slot regions".into()));
                }
                regions.push((r.offset, end));
            }
            checked.push(Slot { input, out });
        }
        let slots = checked;
        let surface_offered = offered.offered(config.codec);
        if !surface_offered {
            return Err(unsupported("codec was not advertised in hello".into()));
        }
        // Contention is transient. Unsupported settings are cached by the host.
        let lease = VideoLease::acquire().map_err(encoder_error)?;
        let record = offered.open_record(config, || trial_record(config, queue, mode)).map_err(unsupported)?;
        let encoder = VtEncoder::new(config, queue).map_err(unsupported)?;
        Ok(Job { id, encoder, config, surface_offered, record, slots, ready: VecDeque::new(), guard, frames: 0, video_bytes: 0, _lease: lease })
    }

    // Only advertise a profile after a real hardware frame at the selected
    // depth. The disposable session cannot consume a live frame or timestamp.
    fn trial_record(config: VtConfig, queue: Queue, mode: Launch) -> Result<Vec<u8>, String> {
        let mut trial = VtEncoder::new(config, queue)?;
        let mut packets = trial.encode(0, Input::Grey)?;
        packets.extend(trial.flush()?);
        if !matches!(packets.as_slice(), [p] if p.key && p.pts == 0 && p.dts == 0) {
            return Err("VideoToolbox trial did not return one initial IDR at time zero".into());
        }
        trial.confirm()?;
        // Only cache or advertise an exact quality probe after verifying
        // that the encoder did not switch rate modes during its first IDR.
        if let Some(q) = mode.exact_quality() {
            trial.quality_readback(q)?;
        }
        record(config.codec, trial.parameter_sets())
    }

    #[test]
    fn cancel_and_failure_release_spill_before_encoder_teardown_but_keep_the_lease() {
        use std::rc::{Rc, Weak};

        struct Teardown {
            spill: Weak<()>,
            lease: Weak<()>,
        }

        impl Drop for Teardown {
            fn drop(&mut self) {
                assert!(self.spill.upgrade().is_none(), "undelivered packet survived into encoder teardown");
                assert!(self.lease.upgrade().is_some(), "another job could start before teardown");
            }
        }

        for cancel in [true, false] {
            // One callback packet has left the batch but did not fit the reply.
            let packet = Rc::new(());
            let lease = Rc::new(());
            let encoder = Teardown { spill: Rc::downgrade(&packet), lease: Rc::downgrade(&lease) };
            let released = Rc::downgrade(&lease);
            let job = Job {
                id: 1,
                ready: VecDeque::from([packet]),
                encoder,
                config: Launch::Legacy(None).probe(VtCodec::H264).unwrap(),
                surface_offered: false,
                record: Vec::new(),
                slots: Vec::new(),
                guard: None,
                frames: 0,
                video_bytes: 0,
                _lease: lease,
            };
            let mut slot = Some(JobSlot::new(job.id, job));
            if cancel {
                JobSlot::end(&mut slot, 1);
            } else {
                let result = slot.as_mut().unwrap().run(|_| Err::<(), _>("late failure"));
                assert_eq!(result, Some(Err("late failure")));
            }
            assert!(released.upgrade().is_none());
        }
    }

    // A VM can have CoreVideo pools but no VT hardware. Exercise every
    // profile that passes the unchanged control probe and report refusals.
    #[test]
    fn asynchronous_streams_preserve_the_control_profiles_and_frame_order() -> Result<(), String> {
        let control = Queue::parse(None)?;
        let queue = Queue::parse(Some("8"))?;
        for codec in VtCodec::ALL {
            let mode = Launch::Legacy(None);
            let config = mode.probe(codec).unwrap();
            if let Err(reason) = trial_record(config, control, mode) {
                eprintln!("{codec:?} hardware control unavailable: {reason}");
                continue;
            }
            let announced = trial_record(config, queue, mode)?;
            let mut encoder = VtEncoder::new(config, queue)?;
            let mut packets = Vec::new();
            let picture = Picture::from(config);
            let count = 3 * queue.delay() + 1;
            for index in 0..count {
                let mut plane = picture.grey();
                plane[0] = 64 + index as u8;
                packets.extend(encoder.encode(index, Input::Planar(&mut plane.as_slice()))?);
                if index == 0 {
                    assert_eq!(record(codec, encoder.parameter_sets())?, announced);
                }
                assert!(encoder.pending() <= queue.delay());
            }
            packets.extend(encoder.flush()?);
            assert_eq!(encoder.pending(), 0);
            assert!(encoder.flush().is_err());
            assert!(encoder.encode(count, Input::Grey).is_err());
            encoder.confirm()?;
            assert_eq!(packets.len() as u64, count);
            assert!(packets[0].key);
            for (index, packet) in packets.iter().enumerate() {
                assert_eq!(packet.pts, index as i64 * i64::from(config.frame_duration));
                assert_eq!(packet.pts, packet.dts);
            }
            eprintln!("{codec:?} hardware streamed and drained {count} pictures");
        }
        Ok(())
    }

    /// The `avcC` or `hvcC` record.
    fn record(codec: VtCodec, sets: Option<ParamSets>) -> Result<Vec<u8>, String> {
        let sets = sets.ok_or("VideoToolbox gave no parameter sets")?;
        if codec != VtCodec::H264 {
            let hvcc = sets.hvcc.ok_or("VideoToolbox gave no hvcC record")?;
            codec.validate_hvcc(&hvcc)?;
            return Ok(hvcc);
        }
        let ([sps], [pps]) = (&sets.sps[..], &sets.pps[..]) else { return Err("more than one parameter set".into()) };
        let &[_, profile, compatibility, level, ..] = &sps[..] else { return Err("the SPS is too short".into()) };
        if profile != 100 {
            return Err("VideoToolbox did not emit H.264 High".into());
        }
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

    fn encode(job: &mut Job, file: &mut File, frame: u64, r: &Value, mode: Launch) -> Result<Vec<Value>, Refusal> {
        let slot = usize::try_from(number(r, "slot").map_err(encoder_error)?)
            .ok()
            .and_then(|i| job.slots.get(i))
            .copied()
            .ok_or_else(|| encoder_error("no such slot"))?;
        let picture = Picture::from(job.config);
        let input = picture.input(r, slot.input.offset, file, job.surface_offered).map_err(encoder_error)?;
        let packets = job.encoder.encode(frame, input).map_err(encoder_error)?;
        if frame == 0 {
            if record(job.config.codec, job.encoder.parameter_sets()).map_err(encoder_error)? != job.record {
                return Err(encoder_error("the first frame came with another codec configuration than announced"));
            }
            if let Some(q) = mode.exact_quality() {
                job.encoder.quality_readback(q).map_err(encoder_error)?;
            }
        }
        job.ready.extend(packets);
        let written = write(job, file, slot.out)?;
        // What did not fit waits for the next slot, but never more than the flush has room for.
        if job.ready.len() as u64 + job.encoder.pending() > job.encoder.delay() {
            return Err(("packet_too_large", "the compressed frames do not fit their slot".into()));
        }
        Ok(written)
    }

    fn flush(job: &mut Job, file: &mut File, r: &Value, mode: Launch) -> Result<(Vec<Value>, Value), Refusal> {
        let tail = job.encoder.pending();
        let started = std::time::Instant::now();
        job.ready.extend(job.encoder.flush().map_err(encoder_error)?);
        let drain = started.elapsed();
        let written = write(job, file, region(&r["out"]).map_err(encoder_error)?)?;
        if !job.ready.is_empty() {
            return Err(("packet_too_large", "the last compressed frames do not fit".into()));
        }
        if let Some(guard) = job.guard {
            guard.validate(job.frames, job.video_bytes).map_err(encoder_error)?;
        }
        let mut reply = json!({"op": "encode.flushed", "job": job.id, "vt_frames": job.frames, "vt_video_bytes": job.video_bytes});
        let include_plan = job.config.max_frame_qp.is_some() || mode.exact_quality().is_some();
        if include_plan {
            job.encoder.confirm().map_err(encoder_error)?;
        }
        job.report(mode, &mut reply, include_plan).map_err(encoder_error)?;
        reply["vt_import_v1"] = job.encoder.import_receipt();
        if let Some(receipt) = job.encoder.queue_receipt(tail, drain) {
            reply["vt_queue_v1"] = receipt;
        }
        Ok((written, reply))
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
