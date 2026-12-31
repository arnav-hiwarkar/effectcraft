//! Exports through the video helper protocol, end to end: the export, the client, a second process
//! and the movie file. **The helper is a stand-in, not hardware**: this binary again, running the
//! built-in H.264 or HEVC encoder with the settings the software export uses. So a right hand-off
//! gives the software export's file, byte for byte, and each way to go wrong has a scenario.
//!
//! Each test runs in a process of its own ([`alone`]): the block list is one per process, and some
//! tests need a limit on file sizes.

use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use craft_video::{h264, hevc};
use effectcraft_engine::project::render_queue::{
    EncoderChoice, EncoderEvidence, OutputFormat, OutputModule, RateControlMode, RenderLog, RenderQueueItem, RenderSettings,
};
use effectcraft_engine::render::disk_cache::DiskCache;
use effectcraft_engine::render_queue::CANCELLED;
use effectcraft_engine::{ExportJob, ExportResult, Exporter};
use effectcraft_export::{ExportError, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, HardwareVideo};
use effectcraft_helper_host::video::wire::{
    Codec, Device, EncodeCaps, EncodeOpen, ErrorCode, MAGIC, PacketRef, Plane, Region, Slot, SurfaceLayout, VideoHello, VideoReply, VideoRequest,
};
use effectcraft_host::FileExporter;
use effectcraft_host::hardware::{HardwareExporter, VideoAdapter, VideoHelperEncoder, VideoProvider};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_time::FrameRate;

/// Synthetic API and session acknowledgements only. All pictures still use software.
const MOCK_API: &str = "EC_STAND_IN_API";
const SCENARIO: &str = "EC_STAND_IN";
const ALONE: &str = "EC_ALONE";
/// Records a hang or a protocol milestone for the isolated parent test.
const MARK: &str = "EC_STAND_IN_MARK";
const FRAMES: u64 = 70;

// Original solid sequence. All four colours round to RGB8 (128,128,128).
// Their limited BT.709 codes change by one in Y, Cb or Cr. Check them in
// the other process before a lossy encoder can hide a missing low bit.
const DEEP: [([f32; 3], [u16; 3]); 4] =
    [([0.5002; 3], [502, 512, 512]), ([0.5014; 3], [503, 512, 512]), ([0.5002, 0.5002, 0.5026], [502, 513, 512]), ([0.5033, 0.5002, 0.5002], [503, 512, 513])];

// --- the stand-in helper --------------------------------------------------------------------

/// Not a test when the environment names a scenario: the helper process.
#[test]
fn stand_in() {
    let Ok(scenario) = std::env::var(SCENARIO) else { return };
    println!(); // (the test harness may have begun a line)
    let mut helper = StandIn { scenario, file: None, open: None, encoder: None, ready: vec![], frame: 0, failed: false };
    for line in std::io::stdin().lock().lines() {
        if !helper.handle(serde_json::from_str(&line.expect("read a request")).expect("parse a request")) {
            break;
        }
    }
    std::process::exit(0);
}

enum Encoder {
    H264(h264::Encoder),
    Hevc(Box<hevc::Encoder>),
}

struct StandIn {
    scenario: String,
    file: Option<File>,
    open: Option<EncodeOpen>,
    encoder: Option<Encoder>,
    ready: Vec<h264::Packet>,
    frame: u64,
    /// It reported an error: later frames of the job get no answer.
    failed: bool,
}

fn say(reply: &VideoReply) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{MAGIC}{}", serde_json::to_string(reply).expect("write a reply")).and_then(|()| out.flush()).expect("answer");
}

fn hang() {
    // (the test may wait for this moment, and then for the end of this process)
    if let Ok(mark) = std::env::var(MARK) {
        std::fs::write(mark, std::process::id().to_string()).expect("mark the moment");
    }
    std::thread::sleep(Duration::from_secs(3600));
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let group = |c: &[u8]| {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        (0..=c.len()).map(|i| DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char).collect::<String>()
    };
    let text: String = bytes.chunks(3).map(group).collect();
    let padding = text.len().next_multiple_of(4) - text.len();
    text + &"=".repeat(padding)
}

impl StandIn {
    fn is(&self, scenario: &str) -> bool {
        self.scenario == scenario
    }

    fn handle(&mut self, request: VideoRequest) -> bool {
        match request {
            VideoRequest::Hello { frames, .. } => self.hello(&frames),
            VideoRequest::EncodeOpen(open) => self.open(open),
            VideoRequest::EncodeSurface { job, frame, slot, layout: SurfaceLayout::P010le } if self.is("deep_surface") => {
                self.p010(job, frame, slot);
            }
            VideoRequest::EncodeFrame { job, frame, slot, planes } => self.frame(job, frame, slot, &planes),
            VideoRequest::EncodeSurface { job, frame, .. } | VideoRequest::SurfacePatch { job, frame, .. } | VideoRequest::RepeatSurface { job, frame, .. } => {
                say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::Unsupported, message: "only planar input was advertised".into() });
            }
            VideoRequest::EncodeFlush { job, out } => self.flush(job, out),
            VideoRequest::Cancel { .. } if self.is("device_lost_then_crash") => std::process::exit(3),
            VideoRequest::Cancel { job } => {
                if self.scenario.starts_with("large_") {
                    std::fs::write(std::env::var_os(MARK).unwrap(), "cancel").unwrap();
                }
                say(&VideoReply::Cancelled { job });
            }
            VideoRequest::EncodeClose { .. } => self.encoder = None,
            VideoRequest::Shutdown => return false,
        }
        true
    }

    fn hello(&mut self, frames: &str) {
        match self.scenario.as_str() {
            "crash_at_start" => std::process::exit(3),
            "hang_at_start" => hang(),
            _ => {}
        }
        self.file = Some(File::options().read(true).write(true).open(frames).expect("open the exchange file"));
        let caps = |codec: &str, profile: &str| EncodeCaps {
            codec: codec.into(),
            profiles: vec![profile.into()],
            bit_depths: vec![8],
            min_size: [16, 16],
            max_size: if self.is("small_only") { [32, 32] } else { [8192, 8192] },
            rate_control: vec!["bitrate".into()],
            surface_formats: vec![],
            repeat_surface: false,
        };
        let mut encode = vec![caps("h264", "high"), caps("hevc", "main")];
        if self.is("deep_surface") || self.is("deep_planar") {
            let mut ten = caps("hevc", "main10");
            ten.bit_depths = vec![10];
            if self.is("deep_surface") {
                ten.surface_formats.push("p010le".into());
            }
            encode.push(ten);
        }
        let bridge = self.scenario.starts_with("bridge_").then(|| std::env::var("EFFECTCRAFT_HW_PROVIDER").expect("per-child API"));
        let device = Device {
            id: bridge.clone().unwrap_or_else(|| "cpu".into()),
            name: "the built-in software encoder".into(),
            api: bridge.unwrap_or_else(|| {
                std::env::var(MOCK_API).unwrap_or_else(|_| if self.is("unconfirmed_vt") { "VideoToolbox" } else { "stand-in, not hardware" }.into())
            }),
            driver: "tests".into(),
            encode,
            decode: vec![],
        };
        let version = if self.is("other_version") { 2 } else { 1 };
        let video = Some(VideoHello { version, app_min: "0.0.1".into(), devices: vec![device] });
        say(&VideoReply::Hello { version: 1, name: "Stand-in".into(), helper_version: "0.0.1".into(), loads: vec![], video });
    }

    fn open(&mut self, open: EncodeOpen) {
        match self.scenario.as_str() {
            "crash_at_open" => std::process::exit(3),
            "hang_at_open" => hang(),
            "refuses" => {
                return say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::OutOfMemory, message: "all encoder sessions are in use".into() });
            }
            _ => {}
        }
        // The other size of a helper that opens something else than it was asked for.
        let w = if self.is("other_size") { open.width + 16 } else { open.width };
        let (mut config, delay, reorder);
        let encoder = match open.codec {
            Codec::H264 => {
                let mut c = h264::EncoderConfig::new(w, open.height, open.rate[0], open.rate[1]);
                (c.format, c.aud, c.keyint) = (h264::PacketFormat::LengthPrefixed, false, open.keyint);
                if self.is("no_key_frames") {
                    c.keyint = u32::MAX;
                    c.scenecut = false;
                }
                // Drop a known packet even when the encoder normally emits groups of three.
                let drop_packet = self.is("drops_one") || self.is("drops_the_last");
                if drop_packet {
                    c.bframes = 0;
                }
                c.rate = h264::RateControl::Vbr { target_kbps: open.bitrate_kbps, max_kbps: open.bitrate_kbps * 3 / 2 };
                c.color = h264::ColorConfig { primaries: 1, transfer: 1, matrix: 1, full_range: false };
                let e = h264::Encoder::new(c).expect("H.264 encoder");
                (config, delay, reorder) = (e.avcc(), if drop_packet { 1 } else { e.delay() as u32 }, u32::from(e.delay() > 0));
                Encoder::H264(e)
            }
            Codec::Hevc => {
                let mut c = hevc::EncoderConfig::new(w, open.height, open.rate[0], open.rate[1]);
                if self.is("deep_surface") || self.is("deep_planar") {
                    assert_eq!((open.profile.as_str(), open.bit_depth), ("main10", 10));
                    c.profile = hevc::Profile::Main10;
                }
                (c.rate, c.keyint) = (hevc::RateControl::Bitrate { kbps: open.bitrate_kbps }, open.keyint);
                (c.colour_primaries, c.transfer_characteristics, c.matrix_coeffs) = (1, 1, 1);
                let e = hevc::Encoder::new(c).expect("HEVC encoder");
                (config, delay, reorder) = (e.hvcc(), if self.scenario.starts_with("vt_queue") { 1 } else { 0 }, 0);
                Encoder::Hevc(Box::new(e))
            }
        };
        if self.is("contradictory_profile") {
            config[1] ^= 1;
        }
        self.encoder = Some(encoder);
        let reply = VideoReply::EncodeOpened {
            job: open.job,
            codec_config: base64(&config),
            delay,
            reorder: Some(reorder),
            hardware: std::env::var_os(MOCK_API).is_some() && !self.is("unconfirmed") && !self.is("bridge_software"),
            vt_quality_permille: None,
        };
        if self.scenario.starts_with("bridge_") && !self.is("bridge_bare") {
            let mut value = serde_json::to_value(reply).expect("open reply");
            let checked = 3 + reorder;
            let average = open.bitrate_kbps;
            let metadata = serde_json::json!({
                "provider":open.device, "profile":open.profile, "bit_depth":open.bit_depth, "probe_frames":checked + delay,
                "requested_rate":{"mode":"vbr","average_kbps":average,"peak_kbps":2*average,"buffer_kbits":2*average,"driver_readback":false},
                "live_probe":{"kind":"forced_idr","codec":open.codec,"width":open.width,"height":open.height,
                    "rate":open.rate,"keyint":open.keyint,"checked_packets":checked}
            });
            value.as_object_mut().unwrap().extend(metadata.as_object().unwrap().clone());
            if self.is("bridge_mf") {
                value["d3d11va_verified_frames"] = serde_json::json!(checked);
            }
            if self.is("bridge_stale") {
                value["live_probe"]["rate"] = serde_json::json!([30, 1]);
            }
            if self.is("bridge_wrong_rate") {
                value["requested_rate"] = serde_json::json!({
                    "mode":"cbr", "average_kbps":average, "peak_kbps":average, "buffer_kbits":average, "driver_readback":false
                });
            }
            if self.is("bridge_partial") {
                value.as_object_mut().unwrap().remove("requested_rate");
            }
            println!("{MAGIC}{value}");
            std::io::stdout().flush().expect("open reply");
        } else {
            say(&reply);
        }
        self.open = Some(open);
    }

    fn read(&mut self, region: Region) -> Vec<u8> {
        let mut data = vec![0; region.len as usize];
        let file = self.file.as_mut().expect("hello came first");
        file.seek(SeekFrom::Start(region.offset)).and_then(|_| file.read_exact(&mut data)).expect("read picture bytes");
        data
    }

    fn p010(&mut self, job: u64, frame: u64, slot: u32) {
        let open = self.open.as_ref().unwrap();
        let input = open.slots[slot as usize].input;
        assert_eq!(input.len, u64::from(open.width) * u64::from(open.height) * 3);
        let bytes = self.read(input);
        let (y, uv) = bytes.split_at(bytes.len() * 2 / 3);
        let component = |i: usize| uv.as_chunks::<4>().0.iter().flat_map(|pair| [pair[i], pair[i + 1]]).collect();
        self.encode_picture(job, frame, slot, [y.to_vec(), component(0), component(2)]);
    }

    fn frame(&mut self, job: u64, frame: u64, slot: u32, planes: &[Plane; 3]) {
        if self.failed {
            return;
        }
        if frame == 0 && self.is("first_submit_lost") {
            std::process::exit(3);
        }
        if frame == 40 {
            if self.scenario.starts_with("large_") {
                std::fs::write(std::env::var_os(MARK).unwrap(), "frame reached").unwrap();
            }
            match self.scenario.as_str() {
                "crash_at_frame" => std::process::exit(3),
                "hang_at_frame" => hang(),
                "device_lost" | "device_lost_then_crash" | "large_loss" => {
                    self.failed = true;
                    return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::DeviceLost, message: "the GPU was reset".into() });
                }
                _ => {}
            }
        }
        assert!(!self.is("deep_surface"), "expected negotiated P010LE");
        if self.is("deep_planar") {
            let open = self.open.as_ref().unwrap();
            let slot = open.slots[slot as usize].input;
            let mut at = slot.offset;
            for (plane, scale) in planes.iter().zip([1, 2, 2]) {
                let (w, h) = (open.width / scale, open.height / scale);
                assert_eq!((plane.offset, plane.size, plane.stride), (at, [w, h], w * 2));
                assert_eq!(plane.len, u64::from(w * 2) * u64::from(h));
                at += plane.len;
            }
            assert_eq!(Some(at), slot.end());
        }
        let picture = planes.each_ref().map(|p| self.read(Region { offset: p.offset, len: p.len }));
        self.encode_picture(job, frame, slot, picture);
    }

    fn encode_picture(&mut self, job: u64, frame: u64, slot: u32, picture: [Vec<u8>; 3]) {
        let shift = if self.is("deep_surface") { 6 } else { 0 };
        let open = self.open.as_ref().expect("a job is open");
        let (w, den) = (open.width as usize, i64::from(open.rate[1]));
        let Slot { out, .. } = open.slots[slot as usize];
        let pts = frame as i64 * den;
        match self.encoder.as_mut().expect("a job is open") {
            Encoder::H264(e) => {
                let [y, u, v] = picture;
                let picture = h264::YuvFrame { y: &y, u: &u, v: &v, y_stride: w, uv_stride: w / 2 };
                self.ready.extend(e.try_encode(&picture, pts).expect("encode"));
            }
            Encoder::Hevc(e) => {
                let [y, u, v] = if open.bit_depth == 10 {
                    let count = w * open.height as usize;
                    let expected = DEEP[frame as usize].1;
                    std::array::from_fn(|i| {
                        let (words, tail) = picture[i].as_chunks::<2>();
                        assert!(tail.is_empty());
                        assert_eq!(words.len(), if i == 0 { count } else { count / 4 });
                        assert!(words.iter().all(|&word| u16::from_le_bytes(word) == expected[i] << shift), "frame {frame}, plane {i}");
                        words.iter().map(|&word| u16::from_le_bytes(word) >> shift).collect::<Vec<_>>()
                    })
                } else {
                    picture.map(|p| p.into_iter().map(u16::from).collect::<Vec<_>>())
                };
                let p = e.encode_at(&hevc::Frame { y: &y, u: &u, v: &v, y_stride: w, uv_stride: w / 2 }, pts).expect("encode");
                self.ready.push(h264::Packet { data: p.data, pts: p.pts, dts: p.dts, keyframe: p.keyframe, frame_type: h264::FrameType::P, qp: 0 });
            }
        }
        self.frame = frame;
        self.answer(job, Some(frame), out);
    }

    fn flush(&mut self, job: u64, out: Region) {
        match self.scenario.as_str() {
            "large_drain" => {
                return say(&VideoReply::Error { job, frame: None, code: ErrorCode::DeviceLost, message: "lost during drain".into() });
            }
            "crash_at_flush" => std::process::exit(3),
            "hang_at_flush" => hang(),
            _ => {}
        }
        if let Some(Encoder::H264(e)) = self.encoder.as_mut() {
            self.ready.extend(e.flush());
        }
        self.answer(job, None, out);
        if self.scenario.starts_with("vt_queue") {
            let tail = if self.is("vt_queue_bad") { 2 } else { 1 };
            let reply = serde_json::json!({
                "op":"encode.flushed", "job":job, "vt_frames":self.frame + 1,
                "vt_queue_v1":{
                    "auto":false, "cap":1, "target":1, "trial":false, "peak":1,
                    "forced":17, "forced_ns":100, "submit_ns":200, "pool_prefix":0, "pool_full":0, "pool_ns":0,
                    "tail":tail, "drain_ns":50, "windows":0, "sampled_depth":0, "sampled_mfps":0, "baseline_mfps":0
                }
            });
            println!("{MAGIC}{reply}");
            std::io::stdout().flush().expect("flush reply");
        } else {
            say(&VideoReply::EncodeFlushed { job });
        }
    }

    /// Everything that is ready, spoilt from frame 40 on as the scenario says.
    fn answer(&mut self, job: u64, frame: Option<u64>, out: Region) {
        let mut ready = std::mem::take(&mut self.ready);
        if self.scenario.starts_with("vt_queue") && frame.is_some_and(|index| index > 0) {
            self.ready.push(ready.pop().expect("delay one HEVC sample until the next reply"));
        }
        if self.frame >= 40 {
            match self.scenario.as_str() {
                "drops_one" if frame == Some(40) => ready.clear(),
                "drops_the_last" if frame == Some(FRAMES - 1) => ready.clear(),
                "swapped_times" => ready.iter_mut().for_each(|p| p.pts += 1),
                // Right NAL lengths and first-slice flags, but no complete slice header.
                "short_header" => {
                    for p in &mut ready {
                        let hevc = matches!(self.encoder, Some(Encoder::Hevc(_)));
                        p.data = match (hevc, p.keyframe) {
                            (false, true) => vec![0, 0, 0, 2, 0x65, 0x80],
                            (false, false) => vec![0, 0, 0, 2, 0x41, 0x80],
                            (true, true) => vec![0, 0, 0, 3, 0x26, 1, 0x80],
                            (true, false) => vec![0, 0, 0, 3, 0x02, 1, 0x80],
                        };
                    }
                }
                "cut_sample" => ready.iter_mut().for_each(|p| p.data.truncate(p.data.len() - 1)),
                "two_in_one" => ready.iter_mut().for_each(|p| p.data.extend(p.data.clone())),
                _ => {}
            }
        }
        if self.is("filler") {
            ready.iter_mut().for_each(|p| p.data.extend(FILLER));
        }
        if self.is("large") || self.scenario.starts_with("large_") {
            // A filler NAL unit, which a decoder skips: 200 kB a frame.
            let filler = [&(200_000u32).to_be_bytes()[..], &[12], &[0xff; 199_998], &[0x80]].concat();
            ready.iter_mut().for_each(|p| p.data.extend(&filler));
        }
        let mut at = 0;
        let mut packets = vec![];
        let file = self.file.as_mut().expect("hello came first");
        for p in ready {
            assert!(at + p.data.len() as u64 <= out.len, "the packets fit");
            file.seek(SeekFrom::Start(out.offset + at)).and_then(|_| file.write_all(&p.data)).expect("write a packet");
            packets.push(PacketRef { offset: at, len: p.data.len() as u64, pts: p.pts, dts: p.dts, key: p.keyframe });
            at += p.data.len() as u64;
        }
        say(&VideoReply::EncodePackets { job, frame, packets });
    }
}

// --- the exports ----------------------------------------------------------------------------

/// Run `test` in a process that runs nothing else, with files of at most `kib` when given.
fn alone(name: &str, kib: Option<u32>, test: impl FnOnce()) {
    isolated(name, kib, &[], test);
}

fn isolated(name: &str, kib: Option<u32>, env: &[(&str, &str)], test: impl FnOnce()) {
    if std::env::var(ALONE).is_ok_and(|n| n == name) {
        return test();
    }
    let exe = std::env::current_exe().expect("this binary");
    let args = ["--exact".to_string(), format!("hardware_video::{name}"), "--nocapture".into()];
    let mut child = match kib {
        None => Command::new(&exe),
        Some(kib) => {
            // (a write past the limit fails, as on a full disk, instead of ending the process)
            let mut sh = Command::new("bash");
            sh.args(["-c", &format!("trap '' XFSZ; ulimit -f {kib}; exec \"$0\" \"$@\"")]).arg(&exe);
            sh
        }
    };
    for key in [
        "EFFECTCRAFT_ENCODER_TRACE",
        "EFFECTCRAFT_FALLBACK_HISTORY",
        "EFFECTCRAFT_CONTINUOUS_SPILL",
        "EFFECTCRAFT_SPLICE_REPLAY",
        "EFFECTCRAFT_PERIOD_REPLAY",
        "EFFECTCRAFT_TESSERA",
        "EFFECTCRAFT_AV1_HOLDS",
    ] {
        child.env_remove(key);
    }
    child.envs(env.iter().copied());
    let config = tempfile::tempdir().expect("settings folder");
    let out = child.args(args).env(ALONE, name).env("EFFECTCRAFT_CONFIG_DIR", config.path()).output().expect("start the test again");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

fn helper(scenario: &'static str) -> VideoHelperEncoder {
    helper_marking(scenario, None)
}

fn helper_marking(scenario: &'static str, mark: Option<PathBuf>) -> VideoHelperEncoder {
    let mut e = VideoHelperEncoder::new(move || {
        let mut c = Command::new(std::env::current_exe().expect("this binary"));
        c.args(["--exact", "hardware_video::stand_in", "--nocapture"]).env(SCENARIO, scenario).envs(mark.iter().map(|m| (MARK, m)));
        c
    });
    if scenario.starts_with("hang") {
        e.options.frame_timeout = Duration::from_millis(700);
        e.options.load_timeout = Duration::from_millis(700);
        e.start_timeout = Duration::from_millis(700);
    }
    e
}

/// A red bar that moves across a dark blue picture.
fn project() -> (Project, ItemId) {
    let mut p = Project::default();
    let rate = FrameRate::new(30_000, 1001);
    let mut comp = Comp::new(128, 80, rate, rate.tick_of(FRAMES as i64));
    comp.background = [0.1, 0.1, 0.4];
    let color = [1.0, 0.0, 0.0];
    for (i, from) in [0, 7, 31, 50].into_iter().enumerate() {
        let width = 24 * (i as u32 + 1);
        let solid = p.add_item("Bar", effectcraft_engine::color::Label::Red, None, ItemKind::Solid(Solid { color, width, height: 80, pixel_aspect: 1.0 }));
        let mut l = build::layer(&mut p, &comp, "Bar", LayerSource::Solid { item: solid }, (width, 80), None);
        l.in_point = rate.tick_of(from);
        comp.layers.push(l);
    }
    let id = p.add_item("Comp 1", effectcraft_engine::color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, id)
}

fn module(format: OutputFormat) -> OutputModule {
    let mut om = OutputModule { bitrate_kbps: 900, keyframe_interval: 60, ..OutputModule::for_format(format) };
    om.codec.rate_control = RateControlMode::Bitrate;
    om
}

fn export(
    with: &dyn Exporter,
    om: &OutputModule,
    path: &Path,
    stop: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<ExportResult, String> {
    let (project, comp) = project();
    export_with_cache(with, om, path, stop, progress, (&project, comp), None)
}

fn export_with_cache(
    with: &dyn Exporter,
    om: &OutputModule,
    path: &Path,
    stop: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64) -> bool,
    (project, comp): (&Project, ItemId),
    kept: Option<&DiskCache>,
) -> Result<ExportResult, String> {
    export_with_budget(with, om, path, stop, progress, (project, comp), (kept, None, kept.is_some()))
}

fn export_with_budget(
    with: &dyn Exporter,
    om: &OutputModule,
    path: &Path,
    stop: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64) -> bool,
    (project, comp): (&Project, ItemId),
    (kept, cache_budget, strict_footage): (Option<&DiskCache>, Option<usize>, bool),
) -> Result<ExportResult, String> {
    let settings = RenderSettings { time_span: effectcraft_engine::project::render_queue::TimeSpan::LengthOfComp, ..Default::default() };
    let mut item = RenderQueueItem::new(1, comp);
    (item.settings, item.output, item.log) = (settings, om.clone(), RenderLog::ErrorsOnly);
    let path = path.to_string_lossy();
    let job = ExportJob {
        strict_footage,
        stop,
        project,
        footage: &effectcraft_engine::render::NoFootage,
        expr: None,
        staged_timeline: false,
        item: &item,
        accel: None,
        path: &path,
        storage: None,
        label: "test".into(),
        nested_switches: true,
        caches: None,
        renderer: None,
        object_matte_warning: None,
        gpu_frames: None,
        cache_budget,
        kept,
    };
    with.export(&job, &mut |done, _| progress(done))
}

/// The software export's file.
fn software(om: &OutputModule, dir: &Path) -> Vec<u8> {
    let path = dir.join("software.mp4");
    export(&FileExporter::default(), om, &path, None, &mut |_| true).expect("software export");
    let bytes = std::fs::read(&path).expect("the software movie");
    std::fs::remove_file(path).expect("remove it");
    bytes
}

/// A filler NAL unit no encoder here writes.
const FILLER: &[u8] = b"\0\0\0\x0a\x0c\xff\xff\xff\xff\xff\xff\xff\xff\x80";

const EARLIER: &[u8] = b"an earlier render";

/// A folder with an earlier render at the output path.
fn earlier() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("output folder");
    let path = dir.path().join("movie.mp4");
    std::fs::write(&path, EARLIER).expect("earlier render");
    (dir, path)
}

fn only_the_earlier_render(dir: &Path, path: &Path, what: &str) {
    let names: Vec<_> =
        std::fs::read_dir(dir).expect("output folder").flatten().map(|e| e.file_name()).filter(|n| !n.to_string_lossy().ends_with(".log")).collect();
    let movie = path.file_name().expect("a name");
    // (the render log of a failed export: `movie.mp4 Logs/`)
    assert!(names.iter().all(|n| n == movie || n.to_string_lossy().contains("Log")), "{what}: {names:?}");
    assert_eq!(std::fs::read(path).expect("the earlier render"), EARLIER, "{what}");
}

#[test]
fn a_movie_through_the_helper_is_the_software_movie_byte_for_byte() {
    alone("a_movie_through_the_helper_is_the_software_movie_byte_for_byte", None, || {
        for format in [OutputFormat::H264, OutputFormat::Hevc] {
            let (dir, path) = earlier();
            let want = software(&module(format), dir.path());
            let r = export(&HardwareExporter::new(helper("ok")), &module(format), &path, None, &mut |_| true).expect("export");
            assert_eq!(r.frames, FRAMES);
            let timing = r.timing.expect("timing");
            assert!(timing.movie.unwrap().encoder_attempt.is_none());
            let encoder = timing.encoder;
            assert!(
                encoder.contains("external encoder (it does not say that it is hardware): stand-in, not hardware")
                    && !encoder.contains("hardware encoder:")
                    && encoder.contains("helper 0.0.1"),
                "{encoder}"
            );
            assert!(std::fs::read(&path).expect("the movie") == want, "{format:?} differs from the software movie");
        }
    });
}

#[test]
fn the_movie_holds_the_helpers_own_packets() {
    alone("the_movie_holds_the_helpers_own_packets", None, || {
        let (_dir, path) = earlier();
        export(&HardwareExporter::new(helper("filler")), &module(OutputFormat::H264), &path, None, &mut |_| true).expect("export");
        let movie = std::fs::read(&path).expect("the movie");
        assert_eq!(movie.windows(FILLER.len()).filter(|w| *w == FILLER).count() as u64, FRAMES);
    });
}

#[test]
fn a_helper_neither_seeds_nor_consumes_software_packets() {
    alone("a_helper_neither_seeds_nor_consumes_software_packets", None, || {
        let (dir, path) = earlier();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).expect("cache");
        let om = module(OutputFormat::H264);
        let (project, comp) = project();
        let run = |exporter: &dyn Exporter| {
            let result = export_with_cache(exporter, &om, &path, None, &mut |_| true, (&project, comp), Some(&cache)).expect("movie");
            cache.flush();
            result.timing.expect("timing").reused_frames
        };
        let external = HardwareExporter::new(helper("filler"));
        assert_eq!(run(&external), 0);
        assert!(!cache.has_encoded());
        let software = FileExporter::default();
        assert_eq!(run(&software), 0);
        assert!(cache.has_encoded());
        let writes = cache.stats().writes;
        assert_eq!(run(&external), 0);
        let film = std::fs::read(&path).expect("movie");
        assert_eq!(film.windows(FILLER.len()).filter(|w| *w == FILLER).count() as u64, FRAMES);
        assert_eq!(cache.stats().writes, writes);
        assert_eq!(run(&software), FRAMES);
        let film = std::fs::read(&path).expect("movie");
        assert!(!film.windows(FILLER.len()).any(|w| w == FILLER));
    });
}

#[test]
fn streamed_fallback_keeps_the_previous_movie_on_stop_or_purge() {
    let name = "streamed_fallback_keeps_the_previous_movie_on_stop_or_purge";
    let env = [("EFFECTCRAFT_CONTINUOUS_SPILL", "1"), ("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")];
    isolated(name, None, &env, || {
        let (dir, path) = earlier();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(cache_dir.path(), 1 << 26).unwrap();
        let (project, comp) = project();
        let om = module(OutputFormat::H264);
        let mut refused = helper("refuses");
        refused.fallback_history = true;
        let exporter = HardwareExporter::new(refused);

        // Seed with the ordinary buffered writer. Force the reader across the
        // same boundary as a large movie without requiring a large free disk.
        let cold = export_with_cache(&exporter, &om, &path, None, &mut |_| true, (&project, comp), Some(&cache)).unwrap();
        cache.flush();
        let initial = cold.timing.unwrap();
        assert_eq!(initial.reused_frames, 0);
        assert_eq!(initial.movie.as_ref().unwrap().choice, EncoderChoice::OpenDeclined);
        assert!(!initial.encoder.contains("streamed complete video from disk"));
        let movie = std::fs::read(&path).unwrap();
        let low = |with: &dyn Exporter, progress: &mut dyn FnMut(u64) -> bool| {
            export_with_budget(with, &om, &path, None, progress, (&project, comp), (Some(&cache), Some(1), true))
        };
        let warm = low(&exporter, &mut |_| true).unwrap().timing.unwrap();
        assert_eq!(warm.reused_frames, FRAMES);
        assert_eq!(warm.movie.as_ref().unwrap().choice, EncoderChoice::CachedVideo);
        assert!(warm.encoder.contains("streamed complete video from disk") && warm.encoder.contains("all encoder sessions are in use"), "{}", warm.encoder);
        assert!(std::fs::read(&path).unwrap() == movie);
        let direct = low(&FileExporter::default(), &mut |_| true).unwrap().timing.unwrap();
        assert_eq!(direct.reused_frames, FRAMES);
        assert!(direct.encoder.contains("streamed complete video from disk"));
        assert!(std::fs::read(&path).unwrap() == movie);

        let mut disabled = helper("refuses");
        disabled.fallback_history = false;
        assert_eq!(low(&HardwareExporter::new(disabled), &mut |_| true).unwrap().timing.unwrap().reused_frames, 0);

        let mut live = helper("filler");
        live.fallback_history = true;
        let active = low(&HardwareExporter::new(live), &mut |_| true).unwrap().timing.unwrap();
        assert_eq!(active.reused_frames, 0);
        assert!(!active.encoder.contains("streamed complete video from disk"));
        assert!(std::fs::read(&path).unwrap().windows(FILLER.len()).any(|w| w == FILLER));

        std::fs::write(&path, EARLIER).unwrap();
        let mut last = 0;
        let stopped = low(&exporter, &mut |done| {
            last = done;
            done == 0
        });
        assert_eq!(stopped.unwrap_err(), CANCELLED);
        assert!(last > 0 && last < FRAMES);
        only_the_earlier_render(dir.path(), &path, "stopped during streamed replay");

        let mut purged = false;
        let invalidated = low(&exporter, &mut |done| {
            if !purged && done > 0 && done < FRAMES {
                let _ = cache.clear();
                purged = true;
            }
            true
        });
        assert!(purged && invalidated.is_err());
        only_the_earlier_render(dir.path(), &path, "purged during streamed replay");
    });
}

fn direct_software_history(streamed: bool) {
    let (dir, path) = earlier();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap();
    let (project, comp) = project();
    let om = module(OutputFormat::H264);
    let with = FileExporter::default();
    let run = |budget| {
        let result = export_with_budget(&with, &om, &path, None, &mut |_| true, (&project, comp), (Some(&cache), budget, true)).unwrap();
        cache.flush();
        result.timing.unwrap()
    };
    // The ordinary seed fits in RAM. Read it under a one-byte budget to
    // exercise the large-video cursor without depending on free disk space.
    assert_eq!(run(None).reused_frames, 0);
    let reference = std::fs::read(&path).unwrap();
    let replay = run(Some(1));
    assert_eq!(replay.reused_frames, FRAMES);
    assert_eq!(replay.encoder.contains("streamed complete video from disk"), streamed);
    assert!(std::fs::read(&path).unwrap() == reference);
}

#[test]
fn direct_software_streams_complete_histories_by_default_on_unix() {
    let name = "direct_software_streams_complete_histories_by_default_on_unix";
    isolated(name, None, &[("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")], || direct_software_history(cfg!(unix)));
}

#[test]
fn direct_software_still_honours_the_buffered_only_setting() {
    let name = "direct_software_still_honours_the_buffered_only_setting";
    let env = [("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"), ("EFFECTCRAFT_CONTINUOUS_SPILL", "0")];
    isolated(name, None, &env, || direct_software_history(false));
}

fn native_refusal_uses_history(enabled: bool, streamed: bool) {
    let (dir, path) = earlier();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap();
    let (project, comp) = project();
    let om = module(OutputFormat::H264);
    let run = |exporter: &dyn Exporter, budget| {
        let result = export_with_budget(exporter, &om, &path, None, &mut |_| true, (&project, comp), (Some(&cache), budget, true)).unwrap();
        cache.flush();
        result.timing.unwrap()
    };
    assert_eq!(run(&FileExporter::default(), None).reused_frames, 0);
    let reference = std::fs::read(&path).unwrap();
    let encoder = VideoHelperEncoder::from_adapters(vec![adapter(VideoProvider::Vaapi, "vaapi", "refuses")]).unwrap();
    // Make the reader cross its payload threshold without a 64 MiB fixture.
    let timing = run(&HardwareExporter::new(encoder), Some(1));
    assert_eq!(timing.encoder.contains("streamed complete video from disk"), streamed);
    // A named adapter's receipt is sanitised (VideoAdapter::refusal): the
    // helper's raw reply text must not leak into it, only the error code.
    assert!(timing.encoder.contains("VAAPI refused (OutOfMemory)"), "{}", timing.encoder);
    assert!(!timing.encoder.contains("all encoder sessions are in use"), "{}", timing.encoder);
    assert_eq!(timing.reused_frames, if enabled { FRAMES } else { 0 });
    assert_eq!(timing.movie.unwrap().choice == EncoderChoice::CachedVideo, enabled);
    assert!(std::fs::read(&path).unwrap() == reference);
}

#[test]
fn native_open_refusal_uses_an_existing_store_by_default() {
    let name = "native_open_refusal_uses_an_existing_store_by_default";
    isolated(name, None, &[("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")], || native_refusal_uses_history(true, cfg!(unix)));
}

#[test]
fn explicit_history_opt_out_still_encodes_fresh_after_refusal() {
    let name = "explicit_history_opt_out_still_encodes_fresh_after_refusal";
    let env = [("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"), ("EFFECTCRAFT_FALLBACK_HISTORY", "0")];
    isolated(name, None, &env, || native_refusal_uses_history(false, false));
}

#[test]
fn turning_off_spill_retains_buffered_fallback_history() {
    let name = "turning_off_spill_retains_buffered_fallback_history";
    let env = [("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"), ("EFFECTCRAFT_CONTINUOUS_SPILL", "0")];
    isolated(name, None, &env, || native_refusal_uses_history(true, false));
}

#[test]
fn only_a_declined_open_can_reuse_a_complete_software_history() {
    alone("only_a_declined_open_can_reuse_a_complete_software_history", None, || {
        let (dir, path) = earlier();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap();
        let (mut project, comp) = project();
        let om = module(OutputFormat::H264);
        let run = |project: &Project, scenario: &'static str, enabled: bool| {
            let mut provider = helper(scenario);
            provider.fallback_history = enabled;
            let exporter = HardwareExporter::new(provider);
            let result = export_with_cache(&exporter, &om, &path, None, &mut |_| true, (project, comp), Some(&cache)).unwrap();
            cache.flush();
            result.timing.unwrap()
        };

        let cold = run(&project, "refuses", true);
        assert_eq!(cold.reused_frames, 0);
        let movie = std::fs::read(&path).unwrap();
        assert!(movie == software(&om, dir.path()));
        assert_eq!(run(&project, "refuses", false).reused_frames, 0);
        let warm = run(&project, "refuses", true);
        assert_eq!(warm.reused_frames, FRAMES);
        assert_eq!(warm.movie.as_ref().unwrap().choice, EncoderChoice::CachedVideo);
        assert!(warm.encoder.contains("all encoder sessions are in use") && warm.encoder.contains("cached software video"), "{}", warm.encoder);
        assert!(std::fs::read(&path).unwrap() == movie);

        // The helper recovered. Its distinctive samples must win even over a complete hit.
        assert_eq!(run(&project, "filler", true).reused_frames, 0);
        assert!(std::fs::read(&path).unwrap().windows(FILLER.len()).any(|w| w == FILLER));
        assert_eq!(run(&project, "refuses", true).reused_frames, FRAMES);
        assert!(std::fs::read(&path).unwrap() == movie);

        project.comp_mut(comp).unwrap().background = [0.7, 0.3, 0.2];
        assert_eq!(run(&project, "refuses", true).reused_frames, 0);
        assert!(std::fs::read(&path).unwrap() != movie);
    });
}

#[test]
fn quality_fallback_remakes_only_the_changed_tail_of_a_matted_movie() {
    use effectcraft_project::render_queue::CodecProfile;
    use effectcraft_project::{MatteKind, TrackMatte};

    let name = "quality_fallback_remakes_only_the_changed_tail_of_a_matted_movie";
    let env = [
        ("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"),
        ("EFFECTCRAFT_TESSERA_REPEATS", "0"),
        ("EFFECTCRAFT_SPLICE_REPLAY", "0"),
        ("EFFECTCRAFT_PERIOD_REPLAY", "0"),
    ];
    isolated(name, None, &env, || {
        let (dir, path) = earlier();
        let (mut original, comp) = project();
        let scene = original.comp_mut(comp).unwrap();
        scene.layers[0].switches.video = false;
        let matte = scene.layers[0].id;
        scene.layers[1].track_matte = Some(TrackMatte { layer: matte, kind: MatteKind::Alpha });
        // The last solid becomes visible midway through a short final group.
        scene.layers[3].in_point = scene.frame_rate.tick_of(FRAMES as i64 - 2);
        let LayerSource::Solid { item } = scene.layers[3].source else { panic!() };
        let mut changed = original.clone();
        let ItemKind::Solid(bar) = &mut changed.items.get_mut(&item).unwrap().kind else { panic!() };
        bar.color = [0.0, 1.0, 0.0];

        for (format, profile) in [(OutputFormat::Hevc, CodecProfile::Main10), (OutputFormat::Av1, CodecProfile::Main)] {
            let cache = DiskCache::open(dir.path().join(format!("{format:?}")), 1 << 26).unwrap();
            let mut om = module(format);
            om.keyframe_interval = 6;
            om.codec.rate_control = RateControlMode::Quality;
            om.codec.profile = profile;
            let run = |project: &Project, om: &OutputModule, enabled: bool| {
                // The plain helper cannot negotiate either quality request.
                let mut provider = helper("ok");
                provider.fallback_history = enabled;
                let exporter = HardwareExporter::new(provider);
                let result = export_with_cache(&exporter, om, &path, None, &mut |_| true, (project, comp), Some(&cache)).unwrap();
                cache.flush();
                (std::fs::read(&path).unwrap(), result.timing.unwrap())
            };
            let fresh = |project: &Project| {
                export_with_cache(&FileExporter::default(), &om, &path, None, &mut |_| true, (project, comp), None).unwrap();
                std::fs::read(&path).unwrap()
            };
            let (seed, cold) = run(&original, &om, true);
            assert_eq!(cold.reused_frames, 0);
            assert!(seed == fresh(&original));
            let reference = fresh(&changed);
            assert!(reference != seed, "{format:?} must show the edit");
            let (edited, partial) = run(&changed, &om, true);
            assert!(edited == reference, "{format:?} retained stale output");
            let interval = u64::from(om.keyframe_interval);
            assert_eq!(partial.reused_frames, FRAMES / interval * interval);
            assert!(partial.encoder.contains("cached software groups") && partial.encoder.contains("hardware encoding was not used"), "{}", partial.encoder);
            let (again, warm) = run(&changed, &om, true);
            assert!(again == reference && warm.reused_frames == FRAMES);
            assert_eq!(run(&changed, &om, false).1.reused_frames, 0);

            // The same pictures at a target bitrate require one continuous history.
            om.codec.rate_control = RateControlMode::Bitrate;
            assert_eq!(run(&original, &om, true).1.reused_frames, 0);
            assert_eq!(run(&changed, &om, true).1.reused_frames, 0);
        }
    });
}

#[test]
fn strict_diskless_refusal_replays_only_closed_quality_groups_by_default() {
    let name = "strict_diskless_refusal_replays_only_closed_quality_groups_by_default";
    isolated(name, None, &[("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")], || {
        let (_dir, path) = earlier();
        let (mut project, comp) = project();
        project.comp_mut(comp).unwrap().layers.truncate(1);
        for format in [OutputFormat::Hevc, OutputFormat::Av1] {
            let mut om = module(format);
            om.keyframe_interval = 5;
            om.codec.rate_control = RateControlMode::Quality;
            let run = |with: &dyn Exporter, strict: bool| {
                let result = export_with_budget(with, &om, &path, None, &mut |_| true, (&project, comp), (None, None, strict)).unwrap();
                (std::fs::read(&path).unwrap(), result.timing.unwrap())
            };
            let (reference, fresh) = run(&FileExporter::default(), true);
            assert!(fresh.packet_replay.is_none());
            let encoder = VideoHelperEncoder::from_adapters(vec![adapter(VideoProvider::Vaapi, "vaapi", "refuses")]).unwrap();
            let exporter = HardwareExporter::new(encoder);
            let (movie, timing) = run(&exporter, true);
            assert!(movie == reference, "{format:?} changed the fallback movie");
            assert_eq!(timing.movie.unwrap().choice, EncoderChoice::OpenDeclined);
            assert_eq!(timing.reused_frames, 0);
            let replay = timing.packet_replay.expect("diskless fallback should replay the hold");
            assert_eq!(replay.muxed_frames, FRAMES - u64::from(om.keyframe_interval));
            assert!(replay.first_miss.is_none());

            let (loose, timing) = run(&exporter, false);
            assert!(loose == reference && timing.packet_replay.is_none());
            let mut disabled = helper("refuses");
            disabled.fallback_history = false;
            let (off, timing) = run(&HardwareExporter::new(disabled), true);
            assert!(off == reference && timing.packet_replay.is_none());
        }
    });
}

#[test]
fn declined_hevc_can_replay_a_cold_hold_then_use_disk_history() {
    let name = "declined_hevc_can_replay_a_cold_hold_then_use_disk_history";
    let env = [("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"), ("EFFECTCRAFT_TESSERA_REPEATS", "0"), ("EFFECTCRAFT_SPLICE_REPLAY", "1")];
    isolated(name, None, &env, || {
        let (dir, path) = earlier();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap();
        let (mut project, comp) = project();
        project.comp_mut(comp).unwrap().layers.truncate(1);
        let mut om = module(OutputFormat::Hevc);
        om.keyframe_interval = 5;
        om.codec.rate_control = RateControlMode::Quality;
        let run = |enabled: bool| {
            let mut provider = helper("ok");
            provider.fallback_history = enabled;
            let exporter = HardwareExporter::new(provider);
            let result = export_with_cache(&exporter, &om, &path, None, &mut |_| true, (&project, comp), Some(&cache)).unwrap();
            cache.flush();
            (std::fs::read(&path).unwrap(), result.timing.unwrap())
        };

        let (reference, off) = run(false);
        assert!(off.packet_replay.is_none() && off.reused_frames == 0);
        let (cold, first) = run(true);
        assert!(cold == reference);
        assert_eq!(first.reused_frames, 0);
        let replay = first.packet_replay.expect("one fresh group and thirteen equal groups");
        assert_eq!(replay.muxed_frames, FRAMES - u64::from(om.keyframe_interval));
        assert_eq!(replay.planned_frames, replay.muxed_frames);
        assert!(replay.first_miss.is_none());

        // Disk hits own the next schedule. Do not count or emit them twice.
        let (warm, second) = run(true);
        assert!(warm == reference);
        assert!(second.packet_replay.is_none());
        assert_eq!(second.reused_frames, FRAMES);
    });
}

#[test]
fn fallback_compares_exposures_of_a_moving_solid_under_a_static_matte() {
    use effectcraft_project::{Keyframe, MatteKind, TrackMatte, Value};
    use effectcraft_time::Tick;

    let name = "fallback_compares_exposures_of_a_moving_solid_under_a_static_matte";
    isolated(name, None, &[("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")], || {
        let (_dir, path) = earlier();
        let (mut project, comp) = project();
        let mut om = module(OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 5;
        let group = u64::from(om.keyframe_interval);
        let scene = project.comp_mut(comp).unwrap();
        scene.layers.truncate(2);
        scene.enable_motion_blur = true;
        scene.shutter_angle = 270.0;
        scene.shutter_phase = 0.0;
        scene.layers[0].switches.video = false;
        let matte = scene.layers[0].id;
        let rate = scene.frame_rate;
        let ink = &mut scene.layers[1];
        ink.in_point = Tick(0);
        ink.track_matte = Some(TrackMatte { layer: matte, kind: MatteKind::Alpha });
        ink.switches.motion_blur = true;
        // Every center is identical. Groups 7 and 9 move the other way
        // during exposure, with the same travel and adaptive sample count.
        let pose = |t, x| Keyframe::new(Tick(t), Value::Vec3([x, 40.0, 0.0])).hold();
        let frame = rate.tick_of(1).0;
        let mut keys = vec![pose(0, 64.0)];
        for g in 0..FRAMES / group {
            let at = rate.tick_of((g * group + 2) as i64).0;
            let x = if matches!(g, 7 | 9) { 86.0 } else { 42.0 };
            keys.extend([pose(at + frame / 8, x), pose(at + 5 * frame / 8, 64.0)]);
        }
        ink.props.prop_mut("transform/position").unwrap().keys = keys;
        let exporter = HardwareExporter::new(helper("refuses"));
        let run = |with: &dyn Exporter, source: &Project, progress: &mut dyn FnMut(u64) -> bool| {
            export_with_budget(with, &om, &path, None, progress, (source, comp), (None, None, true))
        };
        let stopped = run(&exporter, &project, &mut |done| done <= group);
        assert_eq!(stopped.unwrap_err(), CANCELLED);
        assert_eq!(std::fs::read(&path).unwrap(), EARLIER);

        let mut still = project.clone();
        still.comp_mut(comp).unwrap().enable_motion_blur = false;
        let fresh = |source: &Project| {
            run(&FileExporter::default(), source, &mut |_| true).unwrap();
            std::fs::read(&path).unwrap()
        };
        let reference = fresh(&project);
        assert!(reference != fresh(&still), "the motion between centers must affect the movie");
        let timing = run(&exporter, &project, &mut |_| true).unwrap().timing.unwrap();
        assert!(std::fs::read(&path).unwrap() == reference);
        let replay = timing.packet_replay.unwrap();
        assert_eq!(replay.muxed_frames, FRAMES - 2 * group);
        assert!(replay.first_miss.is_none());
    });
}

#[test]
fn a_hidden_alpha_matte_pulse_interrupts_fallback_replay() {
    use effectcraft_project::{MatteKind, TrackMatte};

    let name = "a_hidden_alpha_matte_pulse_interrupts_fallback_replay";
    let env = [("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0"), ("EFFECTCRAFT_TESSERA_REPEATS", "0"), ("EFFECTCRAFT_SPLICE_REPLAY", "1")];
    isolated(name, None, &env, || {
        let (dir, path) = earlier();
        let (mut project, comp) = project();
        let scene = project.comp_mut(comp).unwrap();
        scene.layers.truncate(2);
        let rate = scene.frame_rate;
        scene.layers[0].switches.video = false;
        scene.layers[0].in_point = rate.tick_of(37);
        scene.layers[0].out_point = rate.tick_of(38);
        let matte = scene.layers[0].id;
        scene.layers[1].in_point = rate.tick_of(0);
        scene.layers[1].track_matte = Some(TrackMatte { layer: matte, kind: MatteKind::Alpha });
        let mut om = module(OutputFormat::Hevc);
        om.keyframe_interval = 5;
        om.codec.rate_control = RateControlMode::Quality;
        let run = |project: &Project, name: &str, progress: &mut dyn FnMut(u64) -> bool| {
            let cache = DiskCache::open(dir.path().join(name), 1 << 26).unwrap();
            let mut provider = helper("ok");
            provider.fallback_history = true;
            export_with_cache(&HardwareExporter::new(provider), &om, &path, None, progress, (project, comp), Some(&cache))
        };
        // Stop on the first replayed sample, with the destination already present.
        let mut last = 0;
        let result = run(&project, "cancel", &mut |done| {
            last = done;
            done <= u64::from(om.keyframe_interval)
        });
        assert_eq!(last, u64::from(om.keyframe_interval) + 1);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(std::fs::read(&path).unwrap(), EARLIER);

        let fresh = |project: &Project| {
            export_with_cache(&FileExporter::default(), &om, &path, None, &mut |_| true, (project, comp), None).unwrap();
            std::fs::read(&path).unwrap()
        };
        let mut absent = project.clone();
        absent.comp_mut(comp).unwrap().layers[0].out_point = rate.tick_of(37);
        let reference = fresh(&project);
        assert!(reference != fresh(&absent), "the one-frame matte must affect the movie");
        let timing = run(&project, "pulse", &mut |_| true).unwrap().timing.unwrap();
        assert!(std::fs::read(&path).unwrap() == reference);
        // One group supplies the blank and one contains the isolated pulse.
        let replay = timing.packet_replay.unwrap();
        assert_eq!(replay.muxed_frames, FRAMES - 2 * u64::from(om.keyframe_interval));
        assert!(replay.first_miss.is_none());

        // A shutter may sample a different matte state between ticks.
        let scene = project.comp_mut(comp).unwrap();
        scene.enable_motion_blur = true;
        scene.layers[0].switches.motion_blur = true;
        assert!(run(&project, "blur", &mut |_| true).unwrap().timing.unwrap().packet_replay.is_none());
    });
}

#[test]
fn incompatible_module_never_starts_the_helper() {
    let (dir, path) = earlier();
    let exporter = HardwareExporter::new(VideoHelperEncoder::new(|| panic!("incompatible request reached the helper")));
    let mut om = module(OutputFormat::Hevc);
    om.channels = effectcraft_project::render_queue::Channels::Rgba;
    let why = export(&exporter, &om, &path, None, &mut |_| true).expect_err("no alpha transport");
    assert!(why.contains("alpha"), "{why}");
    only_the_earlier_render(dir.path(), &path, "RGBA");
    om.channels = effectcraft_project::render_queue::Channels::Rgb;
    om.codec.profile = effectcraft_project::render_queue::CodecProfile::Main10;
    let timing = export(&exporter, &om, &path, None, &mut |_| true).expect("software").timing.expect("timing");
    assert!(timing.encoder.contains("hardware encoding was not used") && timing.encoder.contains("8-bit only"), "{}", timing.encoder);
}

#[test]
fn before_the_first_frame_every_failure_gives_the_software_movie_and_the_reason() {
    alone("before_the_first_frame_every_failure_gives_the_software_movie_and_the_reason", None, || {
        let mut constant_quality = module(OutputFormat::Hevc);
        constant_quality.codec.rate_control = RateControlMode::Quality;
        let h264 = module(OutputFormat::H264);
        for (scenario, om, why) in [
            ("ok", &constant_quality, "constant quality"),
            ("small_only", &h264, "can't encode"),
            ("unconfirmed_vt", &h264, "did not confirm an active hardware session"),
            ("other_version", &h264, "speaks video protocol 2"),
            ("refuses", &h264, "all encoder sessions are in use"),
            ("other_size", &h264, "144×80"),
            ("crash_at_start", &h264, "stopped"),
            ("hang_at_start", &h264, "in time"),
            ("crash_at_open", &h264, "stopped"),
            ("hang_at_open", &h264, "in time"),
        ] {
            effectcraft_helper_host::blocklist::clear();
            let (dir, path) = earlier();
            let want = software(om, dir.path());
            let r = export(&HardwareExporter::new(helper(scenario)), om, &path, None, &mut |_| true).expect(scenario);
            let encoder = r.timing.expect("timing").encoder;
            assert!(encoder.contains("software encoder (hardware encoding was not used") && encoder.contains(why), "{scenario}: {encoder}");
            assert!(std::fs::read(&path).expect("the movie") == want, "{scenario}: not the software movie");
        }
        let missing = VideoHelperEncoder::new(|| Command::new("/no/such/helper"));
        let (_dir, path) = earlier();
        let r = export(&HardwareExporter::new(missing), &h264, &path, None, &mut |_| true).expect("no helper");
        assert!(r.timing.expect("timing").encoder.contains("can't start the video helper"));
    });
}

#[test]
fn required_hardware_refuses_without_replacing_the_previous_movie() {
    alone("required_hardware_refuses_without_replacing_the_previous_movie", None, || {
        let (dir, path) = earlier();
        let missing = VideoAdapter::probe(VideoProvider::Qsv, || Command::new("/no/such/helper"));
        let encoder = VideoHelperEncoder::from_adapters(vec![missing]).unwrap();
        let exporter = HardwareExporter::required(encoder).unwrap();
        let error = export(&exporter, &module(OutputFormat::H264), &path, None, &mut |_| true).expect_err("must not retry on software");
        assert!(error.contains("hardware encoding required"), "{error}");
        only_the_earlier_render(dir.path(), &path, "missing hardware");
        assert!(HardwareExporter::required(helper("ok")).is_err());
    });
}

fn adapter(provider: VideoProvider, advertised: &'static str, scenario: &'static str) -> VideoAdapter {
    VideoAdapter::new(provider, move || {
        let mut cmd = Command::new(std::env::current_exe().expect("this binary"));
        cmd.args(["--exact", "hardware_video::stand_in", "--nocapture"]).env(SCENARIO, scenario).env(MOCK_API, advertised);
        cmd
    })
}

#[test]
fn main10_preserves_sub_byte_changes_through_the_exchange_and_open_refusal() {
    use effectcraft_engine::color::Label;
    use effectcraft_project::BitDepth;
    use effectcraft_project::render_queue::CodecProfile;

    alone("main10_preserves_sub_byte_changes_through_the_exchange_and_open_refusal", None, || {
        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc16;
        let rate = FrameRate::FPS_30;
        let mut comp = Comp::new(64, 64, rate, rate.tick_of(DEEP.len() as i64));
        for (index, (color, _)) in DEEP.into_iter().enumerate() {
            let solid = Solid { width: 64, height: 64, pixel_aspect: 1.0, color };
            let item = project.add_item("Swatch", Label::Red, None, ItemKind::Solid(solid));
            let mut layer = build::layer(&mut project, &comp, "Swatch", LayerSource::Solid { item }, (64, 64), None);
            layer.in_point = rate.tick_of(index as i64);
            layer.out_point = rate.tick_of(index as i64 + 1);
            comp.layers.push(layer);
        }
        let id = project.add_item("Sub-byte changes", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = module(OutputFormat::Hevc);
        output.codec.profile = CodecProfile::Main10;
        let (_dir, path) = earlier();
        let run = |exporter: &dyn Exporter| {
            let report = export_with_cache(exporter, &output, &path, None, &mut |_| true, (&project, id), None).unwrap();
            let timing = report.timing.unwrap();
            assert_eq!(timing.frames, DEEP.len() as u64);
            (timing.movie.unwrap().choice, std::fs::read(&path).unwrap())
        };
        let (_, reference) = run(&FileExporter::default());
        for (api, name, scenario, expected) in [
            (VideoProvider::VideoToolbox, "VideoToolbox", "deep_surface", EncoderChoice::ExternalAccepted),
            (VideoProvider::Qsv, "QSV", "deep_planar", EncoderChoice::ExternalAccepted),
            // This device advertises only eight bits. Require a full software retry.
            (VideoProvider::Amf, "AMF", "ok", EncoderChoice::OpenDeclined),
        ] {
            let encoder = VideoHelperEncoder::from_adapters(vec![adapter(api, name, scenario)]).unwrap();
            let (choice, movie) = run(&HardwareExporter::new(encoder));
            assert_eq!(choice, expected, "{scenario}");
            assert!(movie == reference, "{scenario} changed the Main10 movie");
        }
    });
}

#[test]
fn drained_hevc_releases_admission_before_the_last_fragment() {
    use effectcraft_export::{FragmentStream, FragmentedMp4, Job, JobOptions, resources};
    use std::io;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Receiver {
        checkpoints: Mutex<Vec<u64>>,
        finished: AtomicBool,
    }

    impl FragmentStream for Receiver {
        fn bytes(&self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }

        fn checkpoint(&self, samples: u64) -> io::Result<()> {
            if samples == 0 {
                assert!(resources::try_acquire(0, 0, 1).is_none(), "expected a live helper");
            }
            // The delayed final IDR flushes the preceding fragment from write_sample,
            // before mux.finish. A nested job must already be able to start here.
            if samples == FRAMES - 1 {
                let cores = std::thread::available_parallelism().map_or(1, usize::from);
                let _next = resources::try_acquire(cores, 0, 1).expect("drained video still owns the next job's budget");
            }
            self.checkpoints.lock().unwrap().push(samples);
            Ok(())
        }

        fn finish(&self) -> io::Result<()> {
            assert_eq!(*self.checkpoints.lock().unwrap(), (0..=FRAMES).collect::<Vec<_>>());
            assert!(!self.finished.swap(true, Ordering::Relaxed));
            Ok(())
        }
    }

    let env = [("EFFECTCRAFT_PROCESS_RESOURCES", "1"), ("EFFECTCRAFT_PROCESS_SESSIONS", "1")];
    isolated("drained_hevc_releases_admission_before_the_last_fragment", None, &env, || {
        let (project, comp) = project();
        let (_dir, path) = earlier();
        let mut output = module(OutputFormat::Hevc);
        output.audio = effectcraft_project::render_queue::AudioOutput::Off;
        output.keyframe_interval = 1;
        let provider = VideoHelperEncoder::from_adapters(vec![adapter(VideoProvider::VideoToolbox, "VideoToolbox", "vt_queue")]).unwrap();
        let receiver = Receiver::default();
        let job = Job {
            project: &project,
            footage: &effectcraft_engine::render::NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &RenderSettings { time_span: effectcraft_engine::project::render_queue::TimeSpan::LengthOfComp, ..Default::default() },
            output: &output,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { hardware: Some(&provider), fragmented_mp4: Some(FragmentedMp4 { stream: Some(&receiver) }), ..Default::default() },
        };
        let report = effectcraft_export::export(&job, &mut |_| true).unwrap();
        assert!(receiver.finished.load(Ordering::Relaxed));
        let receipt = report.timing.encoder;
        assert!(receipt.contains("VT helper reported") && receipt.contains("tail 1"), "{receipt}");
        let bytes = std::fs::read(&path).unwrap();
        let movie = craft_media::isobmff::open(&bytes).unwrap();
        let samples = &movie.tracks[0].samples;
        assert_eq!(samples.len() as u64, FRAMES);
        assert!(samples.windows(2).all(|pair| pair[0].dts < pair[1].dts));
    });
}

#[test]
fn vt_backpressure_follows_the_validated_tail_into_the_export_receipt() {
    alone("vt_backpressure_follows_the_validated_tail_into_the_export_receipt", None, || {
        for scenario in ["vt_queue", "vt_queue_bad"] {
            let (dir, path) = earlier();
            let encoder = VideoHelperEncoder::from_adapters(vec![adapter(VideoProvider::VideoToolbox, "VideoToolbox", scenario)]).expect("provider");
            let result = export(&HardwareExporter::new(encoder), &module(OutputFormat::Hevc), &path, None, &mut |_| true);
            if scenario == "vt_queue_bad" {
                assert!(result.is_err());
                only_the_earlier_render(dir.path(), &path, scenario);
            } else {
                let receipt = result.expect("complete delayed stream").timing.expect("timing").encoder;
                assert!(receipt.contains("VT helper reported") && receipt.contains("peak pending 1") && receipt.contains("tail 1"), "{receipt}");
            }
        }
    });
}

#[test]
fn only_a_matching_confirmed_session_with_valid_headers_wins() {
    alone("only_a_matching_confirmed_session_with_valid_headers_wins", None, || {
        for format in [OutputFormat::H264, OutputFormat::Hevc] {
            effectcraft_helper_host::blocklist::clear();
            let (dir, path) = earlier();
            let om = module(format);
            let want = software(&om, dir.path());
            let encoder = VideoHelperEncoder::from_adapters(vec![
                adapter(VideoProvider::Nvenc, "vaapi", "ok"),
                adapter(VideoProvider::Amf, "amf", "unconfirmed"),
                adapter(VideoProvider::Qsv, "QSV", "contradictory_profile"),
                adapter(VideoProvider::VideoToolbox, "VideoToolbox", "refuses"),
                adapter(VideoProvider::Vaapi, "vaapi", "ok"),
            ])
            .expect("providers");
            let result = export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).expect("last helper");
            let receipt = result.timing.expect("timing").encoder;
            assert!(receipt.contains("hardware encoder: VAAPI") && receipt.contains("reported by helper"), "{receipt}");
            assert!(
                receipt.contains("no device") && receipt.contains("did not confirm") && receipt.contains("invalid codec") && receipt.contains("OutOfMemory"),
                "{receipt}"
            );
            assert!(std::fs::read(&path).expect("movie") == want, "changed the request for {format:?}");
        }
    });
}

fn bridge(provider: VideoProvider, scenario: &'static str) -> VideoAdapter {
    VideoAdapter::probe(provider, move || {
        let mut cmd = Command::new(std::env::current_exe().expect("this binary"));
        cmd.args(["--exact", "hardware_video::stand_in", "--nocapture"]).env(SCENARIO, scenario).env(MOCK_API, "stand-in");
        // Model an inherited selection which must not override the next attempt.
        cmd.env("EFFECTCRAFT_HW_PROVIDER", "wrong").env("EFFECTCRAFT_HW_RATE", "vbr");
        cmd.env("EFFECTCRAFT_HW_BFRAMES", if scenario == "bridge_lost_b" { "1" } else { "0" });
        cmd
    })
}

#[test]
fn forced_hardware_rejects_an_api_only_bridge_before_publication() {
    alone("forced_hardware_rejects_an_api_only_bridge_before_publication", None, || {
        let (dir, path) = earlier();
        let encoder = VideoHelperEncoder::from_adapters(vec![bridge(VideoProvider::Vaapi, "bridge_ok")]).unwrap();
        let exporter = HardwareExporter::confirmed(encoder).unwrap();
        let error = export(&exporter, &module(OutputFormat::Hevc), &path, None, &mut |_| true).expect_err("no software or API-only substitution");
        assert!(error.contains("physical hardware session unconfirmed"), "{error}");
        only_the_earlier_render(dir.path(), &path, "API-only bridge");
    });
}

#[test]
fn live_probe_rejects_false_evidence_and_never_certifies_software_packets_as_hardware() {
    isolated("live_probe_rejects_false_evidence_and_never_certifies_software_packets_as_hardware", None, &[("EFFECTCRAFT_ENCODER_TRACE", "1")], || {
        for success in [false, true] {
            effectcraft_helper_host::blocklist::clear();
            let (dir, path) = earlier();
            let om = module(OutputFormat::Hevc);
            let want = software(&om, dir.path());
            let mut candidates = vec![
                bridge(VideoProvider::Nvenc, "bridge_bare"),
                bridge(VideoProvider::Qsv, "bridge_stale"),
                bridge(VideoProvider::Amf, "bridge_software"),
                bridge(VideoProvider::Vaapi, "bridge_partial"),
            ];
            if success {
                candidates.push(bridge(VideoProvider::Vaapi, "bridge_ok"));
            }
            let encoder = VideoHelperEncoder::from_adapters(candidates).expect("probe candidates");
            let result = export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).expect("movie");
            let timing = result.timing.expect("timing");
            let movie = timing.movie.unwrap();
            let attempt = movie.encoder_attempt.expect("first open recorded");
            assert_eq!(attempt.evidence, if success { EncoderEvidence::HardwareApiOnly } else { EncoderEvidence::Declined });
            assert!(attempt.open_seconds <= timing.wall_seconds);
            assert!(attempt.discarded_seconds.is_none());
            let receipt = timing.encoder;
            assert!(!receipt.contains("hardware encoder:"), "{receipt}");
            assert!(receipt.contains("NVENC missing or inconsistent live probe") && receipt.contains("QSV missing or inconsistent live probe"), "{receipt}");
            assert!(receipt.contains("AMF did not confirm") && receipt.contains("VAAPI blocked"), "{receipt}");
            if success {
                assert_eq!(movie.choice, EncoderChoice::LiveProbeAccepted);
                assert!(movie.probe.unwrap().checked_packets.is_some());
                assert!(receipt.contains("hardware execution unverified") && receipt.contains("VAAPI (helper reported forced IDR"), "{receipt}");
            } else {
                assert_eq!(movie.choice, EncoderChoice::OpenDeclined);
                assert!(movie.probe.is_none());
                assert!(receipt.contains("software encoder (hardware encoding was not used"), "{receipt}");
            }
            assert!(std::fs::read(&path).expect("movie") == want);
        }
    });
}

#[test]
fn contradictory_live_claims_block_only_the_offending_device_until_retry() {
    alone("contradictory_live_claims_block_only_the_offending_device_until_retry", None, || {
        let (_dir, path) = earlier();
        let om = module(OutputFormat::Hevc);
        let run = |candidates| {
            let encoder = VideoHelperEncoder::from_adapters(candidates).expect("probe candidates");
            export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).unwrap().timing.unwrap().encoder
        };
        for scenario in ["bridge_stale", "bridge_wrong_rate", "bridge_lost_b"] {
            effectcraft_helper_host::blocklist::clear();
            for _ in 0..effectcraft_helper_host::blocklist::CRASH_LIMIT {
                let receipt = run(vec![bridge(VideoProvider::Qsv, scenario)]);
                assert!(receipt.contains("software encoder (hardware encoding was not used"), "{receipt}");
            }
            let receipt = run(vec![bridge(VideoProvider::Qsv, "bridge_ok"), bridge(VideoProvider::Amf, "bridge_ok")]);
            assert!(receipt.contains("QSV device blocked") && receipt.contains("AMF (helper reported forced IDR"), "{receipt}");
            effectcraft_helper_host::blocklist::clear();
            let receipt = run(vec![bridge(VideoProvider::Qsv, "bridge_ok")]);
            assert!(receipt.contains("QSV (helper reported forced IDR"), "{receipt}");
        }
    });
}

/// Exercise the real helper client's local rejection deterministically. A
/// subprocess exit after open could race the first write and test either side
/// of the boundary. Shorten the first plane instead, before any pipe write.
struct ShortPlane(VideoHelperEncoder, bool);
struct OpenedJob<'a> {
    inner: Box<dyn HardwareJob + 'a>,
    cancel: Option<&'a AtomicBool>,
}

impl HardwareVideo for ShortPlane {
    fn requires_hardware_api(&self) -> bool {
        self.1
    }

    fn open<'a>(&'a self, request: &HardwareRequest, stop: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        let inner = self.0.open(request, stop)?;
        Ok(Box::new(OpenedJob { inner, cancel: stop }))
    }
}

impl HardwareJob for OpenedJob<'_> {
    fn description(&self) -> String {
        "discarded session".into()
    }
    fn on_hardware(&self) -> bool {
        self.inner.on_hardware()
    }
    fn codec_config(&self) -> &[u8] {
        self.inner.codec_config()
    }
    fn reorder(&self) -> u32 {
        self.inner.reorder()
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> effectcraft_export::Result<()> {
        let refusal = self.inner.submit(&y[1..], u, v);
        if let Some(stop) = self.cancel {
            stop.store(true, Ordering::Relaxed);
        }
        refusal
    }
    fn no_input_dispatched(&self) -> bool {
        self.inner.no_input_dispatched()
    }
    fn take_packets(&mut self) -> effectcraft_export::Result<Vec<HardwarePacket>> {
        panic!("a refused frame has no packets")
    }
    fn finish(&mut self) -> effectcraft_export::Result<Vec<HardwarePacket>> {
        panic!("a refused session cannot finish")
    }
    fn reject(&mut self, why: &str) {
        panic!("unexpected sample rejection: {why}")
    }
}

#[test]
fn local_first_frame_refusal_restarts_only_before_dispatch() {
    isolated("local_first_frame_refusal_restarts_only_before_dispatch", None, &[("EFFECTCRAFT_ENCODER_TRACE", "1")], || {
        let (project, comp) = project();
        let settings = RenderSettings { time_span: effectcraft_engine::project::render_queue::TimeSpan::LengthOfComp, ..Default::default() };
        let provider = ShortPlane(helper("ok"), false);
        let output = module(OutputFormat::H264);
        let (dir, path) = earlier();
        let want = software(&output, dir.path());
        let mut job = effectcraft_export::Job {
            project: &project,
            footage: &effectcraft_engine::render::NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &output,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: effectcraft_export::JobOptions { hardware: Some(&provider), log: RenderLog::PlusSettings, ..Default::default() },
        };
        let mut done = 0;
        let report = effectcraft_export::export(&job, &mut |p| {
            assert!(p.done >= done && p.done <= FRAMES);
            done = p.done;
            true
        })
        .expect("one software export");
        assert_eq!(done, FRAMES);
        assert!(std::fs::read(&path).unwrap() == want);
        let movie = report.timing.movie.unwrap();
        assert_eq!(movie.choice, EncoderChoice::DeclinedBeforeDispatch);
        assert!(movie.probe.is_none());
        let attempt = movie.encoder_attempt.expect("retry retained the cost of the discarded provider");
        assert_eq!(attempt.evidence, EncoderEvidence::External);
        let discarded = attempt.discarded_seconds.unwrap();
        assert!(attempt.open_seconds <= discarded && discarded <= report.timing.wall_seconds);
        let encoder = report.timing.encoder;
        assert!(
            encoder.contains("built-in software encoder") && encoder.contains("before first frame dispatch") && encoder.contains("job's size"),
            "{encoder}"
        );
        assert!(!encoder.contains("discarded session") && !encoder.contains("input bytes"), "{encoder}");
        assert!(std::fs::read_to_string(report.log.unwrap()).unwrap().contains(&encoder));

        let stop = AtomicBool::new(false);
        job.options.stop = Some(&stop);
        std::fs::write(&path, EARLIER).unwrap();
        let error = effectcraft_export::export(&job, &mut |p| p.done == 0).unwrap_err();
        assert!(stop.load(Ordering::Relaxed) && matches!(error, ExportError::Cancelled));
        only_the_earlier_render(dir.path(), &path, "cancelled before dispatch");

        let named = VideoHelperEncoder::from_adapters(vec![adapter(VideoProvider::Qsv, "QSV", "ok")]).unwrap();
        let strict = ShortPlane(named, true);
        job.options.stop = None;
        job.options.hardware = Some(&strict);
        let error = effectcraft_export::export(&job, &mut |_| true).unwrap_err();
        assert!(matches!(error, ExportError::Encode(ref why) if why.contains("job's size")), "{error}");
        only_the_earlier_render(dir.path(), &path, "required hardware declined before dispatch");
    });
}

#[test]
fn mf_requires_distinct_round_trip_evidence_bound_to_its_own_session() {
    alone("mf_requires_distinct_round_trip_evidence_bound_to_its_own_session", None, || {
        let (dir, path) = earlier();
        let om = module(OutputFormat::Hevc);
        let want = software(&om, dir.path());
        let encoder = VideoHelperEncoder::from_adapters(vec![
            bridge(VideoProvider::MediaFoundation, "bridge_ok"),
            bridge(VideoProvider::Qsv, "bridge_mf"),
            bridge(VideoProvider::MediaFoundation, "bridge_mf"),
        ])
        .expect("probe candidates");
        let result = export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).expect("movie");
        let receipt = result.timing.expect("timing").encoder;
        for expected in
            ["MF missing or inconsistent live probe", "QSV missing or inconsistent live probe", "helper verified D3D11VA", "hardware execution unverified"]
        {
            assert!(receipt.contains(expected), "{receipt}");
        }
        assert!(std::fs::read(&path).expect("movie") == want);
    });
}

#[test]
fn losing_the_first_submit_never_opens_another_provider() {
    alone("losing_the_first_submit_never_opens_another_provider", None, || {
        let (dir, path) = earlier();
        let encoder = VideoHelperEncoder::from_adapters(vec![
            adapter(VideoProvider::Nvenc, "nvenc", "first_submit_lost"),
            VideoAdapter::new(VideoProvider::Amf, || panic!("retried a submitted job")),
        ])
        .expect("providers");
        let error = export(&HardwareExporter::new(encoder), &module(OutputFormat::H264), &path, None, &mut |_| true).expect_err("first submission failed");
        assert!(error.contains("hardware encoding failed"), "{error}");
        only_the_earlier_render(dir.path(), &path, "first submission");
    });
}

#[test]
fn a_vt_quality_point_never_opens_a_bitrate_adapter() {
    alone("a_vt_quality_point_never_opens_a_bitrate_adapter", None, || {
        let (dir, path) = earlier();
        let om = module(OutputFormat::H264);
        let want = software(&om, dir.path());
        let mut encoder = VideoHelperEncoder::from_adapters(vec![VideoAdapter::new(VideoProvider::Qsv, || panic!("translated VT quality"))]).expect("provider");
        encoder.vt_quality_permille = Some(800);
        let result = export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).expect("software fallback");
        let receipt = result.timing.expect("timing").encoder;
        assert!(receipt.contains("software encoder") && !receipt.contains("hardware encoder:"), "{receipt}");
        assert!(std::fs::read(&path).expect("movie") == want);
    });
}

#[test]
fn after_the_first_frame_every_failure_ends_the_export_and_keeps_the_earlier_render() {
    alone("after_the_first_frame_every_failure_ends_the_export_and_keeps_the_earlier_render", None, || {
        for (scenario, why) in [
            ("crash_at_frame", "stopped"),
            ("hang_at_frame", "did not answer a frame"),
            ("device_lost", "the GPU was reset"),
            ("device_lost_then_crash", "the GPU was reset"),
            ("crash_at_flush", "stopped"),
            ("hang_at_flush", "in time"),
            ("drops_one", "decoding time"),
            ("drops_the_last", "were due"),
            ("swapped_times", "no frame is due"),
            ("cut_sample", "NAL units are broken"),
            ("two_in_one", "holds 2 pictures"),
            ("no_key_frames", "a key frame is due"),
        ] {
            effectcraft_helper_host::blocklist::clear();
            let (dir, path) = earlier();
            let started = Instant::now();
            let e = export(&HardwareExporter::new(helper(scenario)), &module(OutputFormat::H264), &path, None, &mut |_| true).expect_err(scenario);
            assert!(e.contains(why), "{scenario}: {e}");
            assert!(started.elapsed() < Duration::from_secs(30), "{scenario}");
            only_the_earlier_render(dir.path(), &path, scenario);
        }
        // Nothing was there before: nothing is left.
        effectcraft_helper_host::blocklist::clear();
        let dir = tempfile::tempdir().expect("output folder");
        let path = dir.path().join("movie.mp4");
        export(&HardwareExporter::new(helper("crash_at_frame")), &module(OutputFormat::H264), &path, None, &mut |_| true).expect_err("crash");
        assert!(!path.exists());
    });
}

#[test]
fn late_failure_never_publishes_or_replaces_a_warm_history() {
    let name = "late_failure_never_publishes_or_replaces_a_warm_history";
    isolated(name, None, &[("EFFECTCRAFT_ASYNC_IO", "1"), ("EFFECTCRAFT_TESSERA_EVEN_GROUPS", "0")], || {
        let root = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(root.path().join("cache"), 1 << 26).unwrap();
        let (project, comp) = project();
        let om = module(OutputFormat::H264);
        let mut refused = helper("refuses");
        refused.fallback_history = true;
        let software = HardwareExporter::new(refused);
        let history = |path: &Path| {
            let r = export_with_cache(&software, &om, path, None, &mut |_| true, (&project, comp), Some(&cache)).unwrap();
            cache.flush();
            r.timing.unwrap().reused_frames
        };
        let seed = root.path().join("seed.mp4");
        assert_eq!(history(&seed), 0);
        let movie = std::fs::read(&seed).unwrap();

        for (scenario, reason, replace) in [
            ("large_loss", "the GPU was reset", true),
            ("large_drain", "lost during drain", false),
            ("large_drain", "lost during drain", true),
            ("large_cancel", CANCELLED, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("movie.mp4");
            if replace {
                std::fs::write(&path, &movie).unwrap();
            }
            let mark = root.path().join(format!("{scenario}-{replace}"));
            let child_mark = mark.clone();
            let adapter = VideoAdapter::new(VideoProvider::Vaapi, move || {
                let mut cmd = Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", "hardware_video::stand_in", "--nocapture"]).env(SCENARIO, scenario).env(MOCK_API, "vaapi").env(MARK, &child_mark);
                cmd
            });
            let never = VideoAdapter::new(VideoProvider::Amf, || panic!("retried after dispatch"));
            let mut provider = VideoHelperEncoder::from_adapters(vec![adapter, never]).unwrap();
            provider.fallback_history = true;
            let exporter = HardwareExporter::new(provider);
            let unchanged = || {
                if replace {
                    assert!(std::fs::read(&path).unwrap() == movie, "{scenario}");
                } else {
                    assert!(!path.exists(), "{scenario}");
                }
            };
            let mut last = 0;
            let mut progress = |done| {
                unchanged();
                assert!(done >= last);
                last = done;
                scenario != "large_cancel" || done < FRAMES
            };
            let result = export_with_cache(&exporter, &om, &path, None, &mut progress, (&project, comp), Some(&cache));
            let error = result.expect_err(scenario);
            assert!(error.contains(reason), "{scenario}: {error}");
            assert!(last > 0, "{scenario}");
            assert_eq!(last == FRAMES, scenario != "large_loss", "{scenario}: {last}");
            assert_eq!(std::fs::read_to_string(&mark).unwrap(), "frame reached", "{scenario}");
            unchanged();
            let log = PathBuf::from(effectcraft_project::render_queue::log_path(&path.to_string_lossy()));
            for entry in std::fs::read_dir(dir.path()).unwrap() {
                let name = entry.unwrap().path();
                assert!(name == path || name == log, "left {name:?}");
            }
            if scenario == "large_cancel" {
                assert!(!log.exists());
            } else {
                let text = std::fs::read_to_string(log).unwrap();
                let phase = if scenario == "large_loss" { "input frame index 40" } else { "encoder drain" };
                assert!(text.contains("hardware encoder: VAAPI") && text.contains(reason) && text.contains(phase), "{text}");
                assert!(!text.contains("cached software video"), "{text}");
            }

            cache.flush();
            assert_eq!(history(&path), FRAMES, "{scenario}");
            assert!(std::fs::read(&path).unwrap() == movie, "{scenario}");
        }
    });
}

#[test]
fn invalid_headers_fall_back_only_before_submission() {
    alone("invalid_headers_fall_back_only_before_submission", None, || {
        for format in [OutputFormat::H264, OutputFormat::Hevc] {
            let om = module(format);
            effectcraft_helper_host::blocklist::clear();
            let (dir, path) = earlier();
            let want = software(&om, dir.path());
            let result = export(&HardwareExporter::new(helper("contradictory_profile")), &om, &path, None, &mut |_| true).expect("software fallback");
            let why = result.timing.expect("timing").encoder;
            assert!(why.contains("software encoder") && why.contains("codec configuration"), "{why}");
            assert!(std::fs::read(&path).expect("movie") == want);

            let (dir, path) = earlier();
            let why = export(&HardwareExporter::new(helper("short_header")), &om, &path, None, &mut |_| true).expect_err("decoder needs a real header");
            assert!(why.contains("invalid video slice header"), "{why}");
            only_the_earlier_render(dir.path(), &path, "short header");
        }
    });
}

#[test]
fn cancelling_a_fallback_sequence_preserves_existing_frames() {
    let dir = tempfile::tempdir().expect("output folder");
    let path = dir.path().join("frames_[#####].png");
    let earlier = dir.path().join("frames_00000.png");
    std::fs::write(&earlier, EARLIER).expect("earlier frame");
    let om = module(OutputFormat::PngSequence);
    let r = export(&HardwareExporter::new(helper("ok")), &om, &path, None, &mut |done| done < 20);
    assert_eq!(r.map(|r| r.path), Err(CANCELLED.to_string()));
    only_the_earlier_render(dir.path(), &earlier, "cancelled sequence");
}

#[test]
fn stopping_the_export_ends_the_helper_at_once_even_when_it_hangs() {
    alone("stopping_the_export_ends_the_helper_at_once_even_when_it_hangs", None, || {
        for scenario in ["hang_at_start", "hang_at_open", "hang_at_frame", "hang_at_flush", "ok"] {
            let (dir, path) = earlier();
            let mark = dir.path().join("mark.log");
            let mut encoder = helper_marking(scenario, Some(mark.clone()));
            encoder.options.frame_timeout = Duration::from_secs(600);
            encoder.options.load_timeout = Duration::from_secs(600);
            encoder.start_timeout = Duration::from_secs(600);
            let stop = AtomicBool::new(false);
            let started = Instant::now();
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    while scenario != "ok" && !std::fs::read(&mark).is_ok_and(|pid| !pid.is_empty()) && started.elapsed() < Duration::from_secs(60) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    stop.store(scenario != "ok", Ordering::Relaxed);
                });
                // (the healthy helper is stopped by the progress callback, as a cancel button does)
                export(&HardwareExporter::new(encoder), &module(OutputFormat::H264), &path, Some(&stop), &mut |done| scenario != "ok" || done < 20)
            });
            assert_eq!(r.map(|r| r.path), Err(CANCELLED.to_string()), "{scenario}");
            assert!(started.elapsed() < Duration::from_secs(60), "{scenario}");
            if scenario != "ok" {
                let pid = std::fs::read_to_string(&mark).expect("the helper got as far as it should");
                assert!(!cfg!(target_os = "linux") || !Path::new("/proc").join(pid).exists(), "{scenario}: the helper still runs");
            }
            only_the_earlier_render(dir.path(), &path, scenario);
        }
        assert!(!effectcraft_helper_host::blocklist::is_blocked("effectcraft-helper-video"), "a stop is not the helper's fault");
    });
}

#[test]
fn a_helper_that_breaks_three_exports_is_not_asked_again() {
    alone("a_helper_that_breaks_three_exports_is_not_asked_again", None, || {
        let om = module(OutputFormat::H264);
        let (_dir, path) = earlier();
        for _ in 0..3 {
            export(&HardwareExporter::new(helper("two_in_one")), &om, &path, None, &mut |_| true).expect_err("a broken helper");
        }
        let r = export(&HardwareExporter::new(helper("ok")), &om, &path, None, &mut |_| true).expect("software");
        let encoder = r.timing.expect("timing").encoder;
        assert!(encoder.contains("software encoder") && encoder.contains("turned off"), "{encoder}");
    });
}

/// The exchange file (5 MiB here) fits and the movie, padded to 14 MB, does not.
#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_ends_the_export_and_keeps_the_earlier_render() {
    alone("a_full_disk_ends_the_export_and_keeps_the_earlier_render", Some(8 << 10), || {
        let (dir, path) = earlier();
        let e = export(&HardwareExporter::new(helper("large")), &module(OutputFormat::H264), &path, None, &mut |_| true).expect_err("a full disk");
        assert!(e.contains("i/o"), "{e}");
        only_the_earlier_render(dir.path(), &path, "full disk");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn no_room_for_the_exchange_file_gives_the_software_movie() {
    alone("no_room_for_the_exchange_file_gives_the_software_movie", Some(1 << 10), || {
        let om = module(OutputFormat::H264);
        let (dir, path) = earlier();
        let want = software(&om, dir.path());
        let r = export(&HardwareExporter::new(helper("ok")), &om, &path, None, &mut |_| true).expect("software");
        let encoder = r.timing.expect("timing").encoder;
        assert!(encoder.contains("software encoder") && encoder.contains("can't reserve"), "{encoder}");
        assert!(std::fs::read(&path).expect("the movie") == want);
    });
}

/// A program that is not the encoder, or not the pinned one, is found out before the first frame.
#[cfg(target_os = "linux")]
#[test]
fn an_unusable_software_encoder_leaves_the_built_in_one_to_make_the_movie() {
    let tools = tempfile::tempdir().expect("a folder");
    let program = tools.path().join("SvtAv1EncApp");
    std::fs::copy("/bin/true", &program).expect("a program that encodes nothing");
    let om = module(OutputFormat::Av1);
    let unpinned = format!("svt-av1={}", program.display());
    let pinned = format!("svt-av1@sha256:{}={}", "00".repeat(32), program.display());
    let missing = format!("aom-av1={}", tools.path().join("aomenc").display());
    let ffmpeg = tools.path().join("ffmpeg");
    std::fs::copy("/bin/true", &ffmpeg).expect("an executable without video output");
    let bad_pin = format!("ffmpeg-aom-rt8@sha256:{}={}", "00".repeat(32), ffmpeg.display());
    let peer = tools.path().join("effectcraft-ffmpeg");
    std::fs::copy(&ffmpeg, &peer).unwrap();
    let (empty_ivf, missing_handshake) = {
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(std::fs::read(&ffmpeg).unwrap());
        (format!("ffmpeg-aom-rt8@sha256:{hash:x}={}", ffmpeg.display()), format!("ffmpeg-shm-rt8@sha256:{hash:x}={}", peer.display()))
    };
    for (specs, why) in [
        (vec![&unpinned], "its trial failed"),
        (vec![&pinned], "pin mismatch"),
        (vec![&missing, &unpinned], "libaom"),
        (vec![&bad_pin], "pin mismatch"),
        (vec![&empty_ivf], "its trial failed"),
        (vec![&missing_handshake], "FFmpeg shared input failed to open"),
    ] {
        let (dir, path) = earlier();
        let want = software(&om, dir.path());
        let adapters = specs.iter().map(|s| s.parse::<VideoAdapter>().expect("an adapter")).collect();
        let encoder = VideoHelperEncoder::from_adapters(adapters).expect("adapters");
        let r = export(&HardwareExporter::new(encoder), &om, &path, None, &mut |_| true).expect("the built-in encoder");
        let encoder = r.timing.expect("timing").encoder;
        assert!(encoder.contains("hardware encoding was not used") && encoder.contains(why), "{encoder}");
        assert!(std::fs::read(&path).expect("the movie") == want, "{why}: not the built-in encoder's movie");
    }
}

#[test]
fn installed_encoder_requires_a_trusted_app_folder_and_defers_launch() {
    use effectcraft_host::hardware::{installed_helper_path, installed_video_helper};

    let app = tempfile::tempdir().unwrap();
    let name = effectcraft_helper_host::video::program_file_name();
    File::create(app.path().join(&name)).unwrap();
    assert!(installed_helper_path(app.path()).is_none());
    let helpers = app.path().join("helpers");
    std::fs::create_dir(&helpers).unwrap();
    let program = helpers.join(name);
    File::create(&program).unwrap();
    assert_eq!(installed_helper_path(app.path()), Some(program));
    assert!(installed_video_helper(app.path()).is_some());
    assert!(installed_helper_path(Path::new(".")).is_none());
}
