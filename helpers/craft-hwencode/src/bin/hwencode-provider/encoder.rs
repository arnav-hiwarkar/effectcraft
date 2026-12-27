mod overlap;

use std::env;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;
use std::io::{self, BufReader, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use craft_hwencode::{Codec, Profile};
use serde_json::{Value, json};

use super::modes::Modes;
use super::nvenc::{self, Trial};
use super::packets::{Packet, Packets};
use super::tail::Tail;
use super::{DELAY, Open, Result, invalid};

#[derive(Clone, Copy)]
pub(super) enum Rate {
    Vbr,
    Cbr,
}

impl Rate {
    fn peak(self, target: u32) -> u32 {
        // Open bounds the target to 500,000 kbit/s.
        match self {
            Self::Vbr => target * 2,
            Self::Cbr => target,
        }
    }

    pub fn receipt(self, p: &Open) -> Value {
        if let Some(target) = p.nvenc_cq {
            return json!({
                "mode":"vbr_cq", "nvenc_cq":target, "average_kbps":0,
                "peak_kbps":target.peak_kbps, "buffer_kbits":target.peak_kbps, "driver_readback":false
            });
        }
        if let Some(qp) = p.hevc_cqp {
            return json!({
                "mode":"cqp", "hevc_cqp":qp, "average_kbps":0, "peak_kbps":0,
                "buffer_kbits":0, "driver_readback":false
            });
        }
        let peak = self.peak(p.bitrate_kbps);
        json!({
            "mode":match self { Self::Cbr => "cbr", Self::Vbr => "vbr" },
            "average_kbps":p.bitrate_kbps, "peak_kbps":peak,
            "buffer_kbits":peak, "driver_readback":false
        })
    }

    fn apply(self, c: &mut Command, api: &str, target: u32) {
        let avg = format!("{target}k");
        let peak = format!("{}k", self.peak(target));
        c.args(["-b:v", &avg, "-maxrate:v", &peak, "-bufsize:v", &peak]);
        if matches!(self, Self::Cbr) {
            c.args(["-minrate:v", &avg]);
        }
        let mode = match (api, self) {
            ("mf", Self::Vbr) => ["-rate_control", "pc_vbr"],
            ("mf", Self::Cbr) => ["-rate_control", "cbr"],
            ("nvenc", Self::Vbr) => ["-rc", "vbr"],
            ("amf", Self::Vbr) => ["-rc", "vbr_peak"],
            ("nvenc" | "amf", Self::Cbr) => ["-rc", "cbr"],
            ("vaapi" | "d3d12va", Self::Vbr) => ["-rc_mode", "VBR"],
            ("vaapi" | "d3d12va", Self::Cbr) => ["-rc_mode", "CBR"],
            // QSV selects CBR for equal target and peak, VBR otherwise.
            _ => return,
        };
        c.args(mode);
    }
}

// Request the same luma QP for IDR and P. No bitrate, VBV, B pictures
// or ROI. These switches are candidates only. The host checks the stream.
fn apply_cqp(c: &mut Command, api: &str, qp: u8) -> Result<()> {
    let q = qp.to_string();
    c.args(["-b:v", "0", "-i_qfactor", "1", "-i_qoffset", "0"]);
    match api {
        "nvenc" => c.args(["-rc", "constqp", "-qp:v", &q, "-spatial-aq", "0", "-temporal-aq", "0"]),
        "amf" => c.args(["-rc", "cqp", "-qp_i", &q, "-qp_p", &q]),
        "qsv" => c.args(["-q:v", &q]),
        "vaapi" | "d3d12va" => c.args(["-rc_mode", "CQP", "-qp:v", &q]),
        _ => return Err(invalid("no fixed-QP translation for this API")),
    };
    Ok(())
}

pub(super) struct Install {
    pub intel_trial: Option<super::intel::Trial>,
    pub api: &'static str,
    pub rate: Rate,
    pub reorder: bool,
    pub trial: Trial,
    pub modes: Modes,
    pub mf_compact: bool,
    pub tail: Option<Tail>,
    #[cfg(unix)]
    file: File,
    #[cfg(unix)]
    node: Option<String>,
    #[cfg(windows)]
    pub(super) program: super::windows::Program,
}

fn hold_length(api: &str, tuning: Option<&str>, reorder: bool) -> Result<Option<u64>> {
    let Some((option, count)) = tuning.and_then(|s| s.split_once('=')) else { return Ok(None) };
    match (api, option) {
        ("mf", "--mf-hold") | ("vaapi", "--vaapi-hold") if !reorder => {}
        (_, "--mf-hold" | "--vaapi-hold") => return Err(invalid("held movies require the selected API and zero B pictures")),
        _ => return Ok(None),
    }
    let frames = count.parse::<u64>().ok().filter(|n| (2..=600).contains(n)).ok_or_else(|| invalid("invalid held movie length"))?;
    Ok(Some(frames))
}

impl Install {
    pub fn load(tuning: Option<&str>) -> Result<Self> {
        let api = match env::var("EFFECTCRAFT_HW_PROVIDER").as_deref() {
            Ok("nvenc") => "nvenc",
            Ok("amf") => "amf",
            #[cfg(unix)]
            Ok("vaapi") => "vaapi",
            #[cfg(windows)]
            Ok("vaapi") => return Err(invalid("VAAPI requires the Linux provider")),
            #[cfg(windows)]
            Ok("mf") => "mf",
            #[cfg(windows)]
            Ok("d3d12va") => "d3d12va",
            Ok("qsv") => "qsv",
            _ => return Err(invalid("select nvenc, amf, qsv, vaapi (Linux) or mf/d3d12va (Windows) explicitly")),
        };
        #[cfg(unix)]
        let (node, intel) = if matches!(api, "qsv" | "vaapi") {
            let path = env::var("EFFECTCRAFT_HW_RENDER_NODE").map_err(|_| invalid("missing DRM render node"))?;
            let suffix = path.strip_prefix("/dev/dri/renderD").ok_or_else(|| invalid("expected a DRM render node"))?;
            if suffix.len() != 3 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("invalid DRM render node"));
            }
            let vendor = std::fs::read_to_string(format!("/sys/class/drm/renderD{suffix}/device/vendor"))?;
            if !(vendor.trim() == "0x8086" || (api == "vaapi" && vendor.trim() == "0x1002")) {
                return Err(invalid("unsupported render node vendor"));
            }
            (Some(path), vendor.trim() == "0x8086")
        } else {
            (None, false)
        };
        #[cfg(windows)]
        let intel = api == "qsv";
        let path = PathBuf::from(env::var_os("EFFECTCRAFT_HW_FFMPEG").ok_or_else(|| invalid("missing encoder path"))?);
        #[cfg(windows)]
        let program = super::windows::Program::open(path)?;
        #[cfg(unix)]
        let file = {
            if !path.is_absolute() || path.file_name().is_none_or(|n| n != "ffmpeg") {
                return Err(invalid("expected the absolute path of a trusted ffmpeg executable"));
            }
            let before = path.symlink_metadata()?;
            if !before.is_file() || before.mode() & 0o6022 != 0 || before.mode() & 0o111 == 0 {
                return Err(invalid("expected a protected regular executable"));
            }
            let mut file = File::open(path)?;
            let after = file.metadata()?;
            let mut magic = [0; 4];
            file.read_exact(&mut magic)?;
            if &magic != b"\x7fELF" || (before.dev(), before.ino(), before.mode()) != (after.dev(), after.ino(), after.mode()) {
                return Err(invalid("expected an unchanged native executable"));
            }
            file
        };
        let rate = match env::var("EFFECTCRAFT_HW_RATE").as_deref() {
            Err(env::VarError::NotPresent) | Ok("vbr") => Rate::Vbr,
            Ok("cbr") => Rate::Cbr,
            _ => return Err(invalid("expected vbr or cbr for hardware bitrate control")),
        };
        let mf_b1 = api == "mf" && tuning == Some("--mf-b1");
        let b1 = tuning.is_some_and(|arg| arg.starts_with("--encode-mode=b1-"));
        let reorder = match env::var("EFFECTCRAFT_HW_BFRAMES").as_deref() {
            Err(env::VarError::NotPresent) | Ok("1") if mf_b1 && matches!(rate, Rate::Vbr) => true,
            Err(env::VarError::NotPresent) if b1 && matches!(rate, Rate::Vbr) => true,
            Err(env::VarError::NotPresent) | Ok("0") if !mf_b1 && !b1 => false,
            Ok("1") if !matches!(api, "mf" | "d3d12va") && matches!(rate, Rate::Vbr) => true,
            _ => return Err(invalid("expected 0 or 1 hardware B-frames, D3D12VA requires zero and MF reordering requires the explicit VBR trial")),
        };
        let trial = Trial::parse(env::var_os("EFFECTCRAFT_NVENC_TRIAL").as_deref(), api, rate, reorder)?;
        let explicit_rate = env::var_os("EFFECTCRAFT_HW_RATE").is_some();
        let tail = match (api, tuning) {
            ("nvenc", Some(arg)) if arg.starts_with("--nvenc-tail=") => {
                if reorder || trial != Trial::Off || !matches!(rate, Rate::Vbr) {
                    return Err(invalid("NVENC tail requires VBR without B pictures or tuning"));
                }
                Some(Tail::parse(&arg["--nvenc-tail=".len()..])?)
            }
            _ => hold_length(api, tuning, reorder)?.map(|n| Tail::new(n, n)).transpose()?,
        };
        let mf_compact = api == "mf" && (tuning == Some("--mf-compact") || tail.is_some());
        let (intel_trial, modes) = match tuning {
            Some(_) if mf_compact || mf_b1 || tail.is_some() => (None, Modes::Bitrate),
            Some(arg) => {
                if let Some(value) = arg.strip_prefix("--intel-tune=") {
                    (Some(super::intel::Trial::parse(value, api, intel, reorder)?), Modes::Bitrate)
                } else {
                    let value = arg.strip_prefix("--encode-mode=").ok_or_else(|| invalid("invalid encoder trial"))?;
                    (None, Modes::parse(value, api, intel, reorder, rate, explicit_rate)?)
                }
            }
            None if api != "mf" && trial == Trial::Off && !reorder && !explicit_rate => (None, Modes::Default),
            None => (None, Modes::Bitrate),
        };
        Ok(Self {
            trial,
            api,
            intel_trial,
            reorder,
            rate,
            modes,
            mf_compact,
            tail,
            #[cfg(unix)]
            file,
            #[cfg(unix)]
            node,
            #[cfg(windows)]
            program,
        })
    }

    pub fn supports_cq(&self, codec: Codec) -> bool {
        self.api == "nvenc" && codec == Codec::Hevc && matches!(self.modes, Modes::Default) && self.trial == Trial::Off && !self.reorder
    }

    pub fn forced_probe(&self) -> u64 {
        if self.trial != Trial::Off {
            nvenc::CUT as u64
        } else if self.reorder {
            3
        } else {
            2
        }
    }

    pub fn preroll(&self) -> u64 {
        self.forced_probe() + 1 + DELAY
    }

    pub fn vaapi_loop(&self) -> bool {
        self.modes.surface_probe() || (self.api == "vaapi" && self.tail.is_some())
    }

    fn probe_copies(&self, p: &Open) -> u64 {
        self.preroll() - self.probe_inputs(p)
    }

    // Compact MF sends the coloured markers before looping black.
    // Clone modes duplicate black. CQ repeats a textured input.
    pub fn probe_inputs(&self, p: &Open) -> u64 {
        if self.mf_compact {
            self.forced_probe() + 2
        } else if self.modes.clone_probe() || self.vaapi_loop() || p.nvenc_cq.is_some() || self.tail.is_some() {
            1
        } else {
            self.preroll()
        }
    }

    fn command(&self, p: &Open, trial: Trial) -> Result<Command> {
        // Keep this exact descriptor open across spawn. No shell, search,
        // inherited loader settings, plugins, user arguments or file output.
        #[cfg(unix)]
        let mut c = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        #[cfg(unix)]
        c.current_dir("/").env_clear().env("LC_ALL", "C");
        #[cfg(windows)]
        let mut c = self.program.command();
        c.args(["-nostdin", "-v", "quiet", "-nostats", "-xerror", "-filter_threads", "1"]);
        #[cfg(windows)]
        let upload = matches!(self.api, "qsv" | "mf");
        #[cfg(windows)]
        if self.api == "mf" {
            c.args(["-init_hw_device", "d3d11va=hw", "-filter_hw_device", "hw"]);
        } else if upload {
            c.args(["-init_hw_device", "qsv=hw:hw,child_device_type=d3d11va", "-filter_hw_device", "hw"]);
        }
        #[cfg(unix)]
        let upload = self.node.is_some();
        #[cfg(unix)]
        if let Some(node) = &self.node {
            let device = if self.api == "qsv" { format!("qsv=hw:hw,child_device={node},child_device_type=vaapi") } else { format!("vaapi=hw:{node}") };
            c.args(["-init_hw_device", &device, "-filter_hw_device", "hw"]);
        }
        if self.api == "d3d12va" {
            if self.reorder || !matches!(self.modes, Modes::Default | Modes::Bitrate) {
                return Err(invalid("D3D12VA requires an untuned IP session"));
            }
            c.args(["-init_hw_device", "d3d12va=hw:0", "-filter_hw_device", "hw"]);
        }
        let codec = p.codec_name();
        let profile = match p.profile {
            // Use the codec profile numbers even on builds without named MF presets.
            Profile::High if self.api == "mf" => "100",
            Profile::Main if self.api == "mf" => "1",
            Profile::High => "high",
            Profile::Main => "main",
            Profile::Main10 => "main10",
            _ => return Err(invalid("unsupported hardware profile")),
        };
        if p.nvenc_cq.is_some() {
            if !self.supports_cq(p.codec) || trial != Trial::Off {
                return Err(invalid("NVENC target quality conflicts with provider settings"));
            }
        } else {
            self.modes.check(p.codec, p.hevc_cqp.is_some())?;
        }
        let pixels = if p.bit_depth == 10 { "p010le" } else { "nv12" };
        // Fail when an installation cannot consume this format directly.
        c.args(["-noauto_conversion_filters", "-probesize", "32", "-analyzeduration", "1", "-f", "rawvideo", "-pixel_format", pixels]);
        c.args(["-video_size", &format!("{}x{}", p.width, p.height), "-framerate", &format!("{}/{}", p.rate[0], p.rate[1])]);
        c.args(["-i", "pipe:0", "-map", "0:v:0", "-fps_mode", "passthrough"]);
        if self.api == "d3d12va" {
            // Require hardware surfaces. Never let filter negotiation add
            // a CPU conversion or fall back to a different encoder.
            c.args(["-vf", "hwupload,format=d3d12"]);
        } else if self.mf_compact || self.vaapi_loop() {
            let start = self.probe_inputs(p) - 1;
            let copies = self.probe_copies(p);
            let upload = if self.mf_compact {
                "hwupload,format=d3d11".to_string()
            } else {
                let queue = p.vaapi_queue.ok_or_else(|| invalid("missing VAAPI upload queue"))?;
                format!("hwupload=extra_hw_frames={}", queue.extra)
            };
            let mut filter = format!("{upload},loop=loop={copies}:size=1:start={start}");
            if let Some(tail) = self.tail {
                // EOF follows the first movie picture. Clone only that final
                // uploaded surface, never the last black probe picture.
                filter.push_str(&format!(",tpad=start_mode=clone:stop_mode=clone:stop={}", tail.held - 1));
            }
            c.arg("-vf").arg(filter);
        } else if let Some(tail) = self.tail {
            // Clone on the CUDA side of upload. The first raw input is
            // black, the last is the actual final movie picture.
            let filter = format!("hwupload_cuda=device=0,tpad=start={}:start_mode=clone:stop={}:stop_mode=clone", self.probe_copies(p), tail.held - 1);
            c.arg("-vf").arg(filter);
        } else if self.modes.clone_probe() || p.nvenc_cq.is_some() {
            let mut filter = format!("tpad=start={}:start_mode=clone:stop_mode=clone", self.probe_copies(p));
            if upload {
                filter.push_str(",hwupload=extra_hw_frames=16");
            }
            c.arg("-vf").arg(filter);
        } else if self.api == "mf" {
            c.args(["-vf", "hwupload,format=d3d11"]);
        } else if let Some(queue) = p.vaapi_queue {
            c.args(["-vf", &format!("hwupload=extra_hw_frames={}", queue.extra)]);
        } else if upload {
            c.args(["-vf", "hwupload=extra_hw_frames=16"]);
        }
        c.args(["-c:v", &format!("{codec}_{}", self.api), "-profile:v", profile, "-bf", if self.reorder { "1" } else { "0" }, "-g", &p.keyint.to_string()]);
        if let Some(target) = p.nvenc_cq {
            target.apply(&mut c);
        } else if let Some(qp) = p.hevc_cqp {
            apply_cqp(&mut c, self.api, qp)?;
        } else {
            self.rate.apply(&mut c, self.api, p.bitrate_kbps);
        }
        // Exercise forced intra behavior during probe, at movie start and
        // every movie GOP. Validate actual IDR NALs independently.
        let (probe, start) = (self.forced_probe(), self.preroll());
        let force = format!("expr:eq(n,{probe})+gte(n,{start})*eq(mod(n-{start},{}),0)", p.keyint);
        c.args(["-force_key_frames", &force]);
        c.args(["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
        match self.api {
            "d3d12va" => c.args(["-async_depth", "1", "-idr_interval", "0"]),
            "mf" => c.args(["-hw_encoding", "1"]),
            "nvenc" if trial != Trial::Off => trial.apply(&mut c, p.codec, self.trial),
            "nvenc" if self.reorder => c.args(["-gpu", "0", "-forced-idr", "1", "-delay", "3", "-rc-lookahead", "0"]),
            "nvenc" => c.args(["-gpu", "0", "-forced-idr", "1", "-delay", "0", "-zerolatency", "1", "-rc-lookahead", "0"]),
            "qsv" if p.codec == Codec::H264 => c.args(["-async_depth", self.modes.qsv_depth(), "-forced_idr", "1", "-look_ahead", "0"]),
            "qsv" => c.args(["-async_depth", self.modes.qsv_depth(), "-forced_idr", "1"]),
            "amf" if self.reorder => c.args(["-usage", "transcoding"]),
            "amf" => c.args(["-usage", "lowlatency"]),
            "vaapi" => c.arg("-async_depth").arg(p.vaapi_queue.map_or(1, |q| q.depth).to_string()),
            _ => return Err(invalid("unknown hardware provider")),
        };
        self.modes.apply(&mut c)?;
        if let Some(trial) = self.intel_trial {
            trial.apply(&mut c, self.api)?;
        }
        if self.reorder {
            // Keep the signed DTS origin in both tee and the timing stream.
            c.args(["-avoid_negative_ts", "disabled"]);
        }
        let timing = if self.reorder { ":avoid_negative_ts=disabled" } else { "" };
        c.args(["-f", "tee", &format!("[f=framecrc:flush_packets=1{timing}]pipe:2|[f={codec}:flush_packets=1]pipe:1")]);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        Ok(c)
    }
}

pub(super) struct Guard(pub(super) Child);

impl Drop for Guard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.0.kill();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            if !matches!(self.0.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

type Output<T> = Result<Option<T>>;

// A lookahead packet released before its future input even started
// contradicts the probe. Check at the pipe reader, before the output FIFO
// and host delay can hide the shortfall. Queuing alone cannot prove tuning.
#[derive(Default)]
struct Submissions {
    started: AtomicU64,
    draining: AtomicBool,
}

// The host can cache Unsupported and retry a different NVENC trial.
// A corrupt packet stream says nothing about which settings are supported.
fn packet_error(trial: Trial, error: io::Error) -> io::Error {
    if trial != Trial::Off && error.kind() == io::ErrorKind::InvalidData { io::Error::other(error) } else { error }
}

fn read_packet(stream: &mut Packets<impl io::BufRead, impl io::Read>, size: [u32; 2], rate: [u32; 2], codec: &str, trial: Trial) -> Output<Packet> {
    stream.next(size, rate, codec).map_err(|error| packet_error(trial, error))
}

impl Submissions {
    fn check(&self, emitted: u64, pts: i64, trial: Trial) -> Result<()> {
        let submitted = self.started.load(Ordering::Acquire);
        if emitted > submitted || pts as u64 >= submitted {
            return Err(packet_error(trial, invalid("unrequested encoder packet")));
        }
        if submitted - emitted < trial.depth() as u64 && !self.draining.load(Ordering::Acquire) {
            return Err(invalid("NVENC packet arrived before the requested lookahead input"));
        }
        Ok(())
    }
}

pub(super) struct Encoder {
    child: Guard,
    input: Option<SyncSender<Vec<u8>>>,
    written: Receiver<Output<Vec<u8>>>,
    overlap: Option<overlap::Overlap>,
    output: Receiver<Output<Packet>>,
    terminal: Arc<ReaderEnd>,
}

// Publish a terminal observation before queueing it behind any valid
// delayed packets. The FIFO remains the sole owner of every packet.
// EOF is expected during drain, so only probe code consults this signal.
#[derive(Default)]
struct ReaderEnd(OnceLock<io::Error>);

impl ReaderEnd {
    fn observe(&self, next: &Output<Packet>) -> bool {
        let error = match next {
            Ok(Some(_)) => return false,
            Ok(None) => io::Error::new(io::ErrorKind::UnexpectedEof, "encoder closed its probe output"),
            Err(error) => io::Error::new(error.kind(), error.to_string()),
        };
        let _ = self.0.set(error);
        true
    }

    fn check(&self) -> Result<()> {
        match self.0.get() {
            Some(error) => Err(io::Error::new(error.kind(), error.to_string())),
            None => Ok(()),
        }
    }
}

fn receive<T>(rx: &Receiver<Output<T>>, by: Instant) -> Output<T> {
    rx.recv_timeout(by.saturating_duration_since(Instant::now())).map_err(|e| match e {
        mpsc::RecvTimeoutError::Timeout => io::Error::new(io::ErrorKind::TimedOut, "encoder stalled"),
        mpsc::RecvTimeoutError::Disconnected => io::Error::new(io::ErrorKind::BrokenPipe, "encoder stopped"),
    })?
}

// The reader can already know the probe failed while the writer is
// blocked on the next picture. Check both without waiting for a packet
// the driver may legitimately delay until the end of preroll.
fn probe_write(
    written: &Receiver<Output<Vec<u8>>>,
    output: &Receiver<Output<Packet>>,
    terminal: &ReaderEnd,
    by: Instant,
    pending: &mut std::ops::Range<u64>,
    mut check: impl FnMut(u64, Packet) -> Result<()>,
) -> Result<Vec<u8>> {
    let mut picture = None;
    loop {
        while !pending.is_empty() {
            let packet = match output.try_recv() {
                Ok(packet) => packet?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "encoder lost probe pictures"))?,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "encoder stopped during probe")),
            };
            check(pending.start, packet)?;
            pending.start += 1;
        }
        // Keep watching for a parser failure or EOF even after the last
        // required IDR, without removing any of the unverified tail.
        terminal.check()?;
        if let Some(bytes) = picture {
            return Ok(bytes);
        }
        let left = by.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "encoder probe stalled"));
        }
        match written.recv_timeout(left.min(Duration::from_millis(10))) {
            Ok(ack) => picture = Some(ack?.ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "picture pipe closed early"))?),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "picture writer stopped")),
        }
    }
}

// Never infer a crash from an ordinary nonzero exit (including negative
// encoder return codes on Windows). On Unix, signal death has no exit code.
fn exit_error(status: ExitStatus, otherwise: io::Error) -> io::Error {
    if status.code().is_none() { io::Error::new(io::ErrorKind::ConnectionAborted, "encoder killed by signal") } else { otherwise }
}

impl Encoder {
    pub fn start(install: &Install, p: &Open, trial: Trial) -> Result<Self> {
        let mut child = Guard(install.command(p, trial)?.spawn()?);
        let mut stdin = child.0.stdin.take().ok_or_else(|| invalid("missing picture pipe"))?;
        let stdout = child.0.stdout.take().ok_or_else(|| invalid("missing packet pipe"))?;
        let stderr = child.0.stderr.take().ok_or_else(|| invalid("missing timing pipe"))?;
        let (input, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        let (ack, written) = mpsc::sync_channel(1);
        // Even while the main thread waits for a write, every issued picture
        // including the current one has room for a full packet.
        let outstanding = 2 * DELAY + 1;
        let (send, output) = mpsc::sync_channel(install.preroll().max(outstanding) as usize);
        let submissions = Arc::new(Submissions::default());
        let writes = submissions.clone();
        let inputs = install.probe_inputs(p);
        let copies = install.probe_copies(p);
        let tail = install.tail;
        thread::Builder::new().spawn(move || {
            for (ordinal, frame) in (1u64..).zip(frames) {
                // Permit the loop's output only when its source write starts.
                // The first movie write still earns only its own packet here.
                let credit = if ordinal == inputs { 1 + copies } else { 1 };
                writes.started.fetch_add(credit, Ordering::Release);
                if let Err(e) = stdin.write_all(&frame) {
                    let _ = ack.send(Err(e));
                    return;
                }
                // tpad cannot release clones until stdin closes. Grant them
                // only once the final raw movie input has been written.
                if let Some(tail) = tail {
                    let extra = tail.extra_credit(ordinal, inputs);
                    if extra > 0 {
                        writes.started.fetch_add(extra, Ordering::Release);
                    }
                }
                if ack.send(Ok(Some(frame))).is_err() {
                    return;
                }
            }
            // EOF may release a short suffix immediately. Publish before closing.
            writes.draining.store(true, Ordering::Release);
            drop(stdin);
            let _ = ack.send(Ok(None));
        })?;
        let reorder = install.reorder;
        let (size, rate, codec) = ([p.width, p.height], p.rate, p.codec_name());
        let terminal = Arc::new(ReaderEnd::default());
        let reader = terminal.clone();
        thread::Builder::new().spawn(move || {
            let mut stream = Packets::new(BufReader::new(stderr), stdout, reorder);
            let mut count = 0;
            loop {
                let mut next = read_packet(&mut stream, size, rate, codec, trial);
                if let Ok(Some(packet)) = &next {
                    count += 1;
                    if let Err(error) = submissions.check(count, packet.pts, trial) {
                        next = Err(error);
                    }
                }
                let end = reader.observe(&next);
                if send.send(next).is_err() || end {
                    break;
                }
            }
        })?;
        Ok(Self { child, input: Some(input), written, output, terminal, overlap: overlap::Overlap::trial(install, p) })
    }

    // Check before Guard kills the process. A pipe failure alone does not
    // prove that the encoder crashed, and our own cleanup must never count.
    pub fn probe_error(&mut self, error: io::Error, by: Instant) -> io::Error {
        // A closed pipe can precede the process becoming waitable. Spend
        // only a small part of the existing deadline resolving that race.
        // A normal EOF during intentional drain is not a probe failure.
        let lost = matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof);
        let until = by.min(Instant::now() + Duration::from_millis(10));
        let mut delay = Duration::from_micros(100);
        loop {
            match self.child.0.try_wait() {
                Ok(Some(status)) => return exit_error(status, error),
                Ok(None) if lost => {}
                _ => return error,
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return error;
            }
            thread::sleep(delay.min(left));
            delay = (delay * 2).min(Duration::from_millis(2));
        }
    }

    pub fn active(&mut self, by: Instant) -> Result<()> {
        if let Some(status) = self.child.0.try_wait()? {
            return Err(exit_error(status, io::Error::new(io::ErrorKind::UnexpectedEof, "encoder exited during probe")));
        }
        self.terminal.check().map_err(|error| self.probe_error(error, by))
    }

    fn submit(&self, frame: Vec<u8>) -> Result<()> {
        let input = self.input.as_ref().ok_or_else(|| invalid("input already closed"))?;
        input.try_send(frame).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "picture writer unavailable"))
    }

    pub fn preroll(
        &self,
        picture: &mut super::Picture,
        frames: u64,
        checks: u64,
        by: Instant,
        mut paint: impl FnMut(&mut super::Picture, u64),
        mut check: impl FnMut(u64, Packet) -> Result<()>,
    ) -> Result<()> {
        let mut pending = 0..checks;
        for frame in 0..frames {
            self.terminal.check()?;
            paint(picture, frame);
            // Time spent painting or on earlier trial sessions is not a
            // stalled pipe. Do not submit another frame after the deadline.
            if Instant::now() >= by {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "no probe time left"));
            }
            self.submit(std::mem::take(&mut picture.bytes))?;
            picture.bytes = probe_write(&self.written, &self.output, &self.terminal, by, &mut pending, &mut check)?;
        }
        for index in pending {
            check(index, self.packet(by)?)?;
        }
        self.terminal.check()
    }

    pub fn packet(&self, by: Instant) -> Result<Packet> {
        receive(&self.output, by)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "encoder lost pictures"))
    }

    pub fn close_input(&mut self, by: Instant) -> Result<()> {
        if let Some(queue) = &mut self.overlap {
            queue.join(&self.written)?;
        }
        self.input.take();
        if receive(&self.written, by)?.is_some() {
            return Err(invalid("unexpected write acknowledgement"));
        }
        Ok(())
    }

    pub fn finish(&mut self, by: Instant) -> Result<()> {
        if receive(&self.output, by)?.is_some() {
            return Err(invalid("extra output after last picture"));
        }
        loop {
            match self.child.0.try_wait()? {
                Some(status) if status.success() => return Ok(()),
                Some(status) => return Err(exit_error(status, invalid("encoder failed on drain"))),
                None if Instant::now() >= by => return Err(io::Error::new(io::ErrorKind::TimedOut, "encoder did not exit")),
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_trial_future_credit_cannot_shrink_until_eof() {
        for trial in [Trial::Lookahead, Trial::Lookahead3, Trial::TemporalLookahead] {
            let input = Submissions::default();
            let emitted = 154;
            let pts = emitted as i64 - 1;
            input.started.store(emitted + trial.depth() as u64, Ordering::Release);
            input.check(emitted, pts, trial).unwrap();
            // The next packet is still within the raw submission count.
            // It can no longer have used the measured number of future inputs.
            let early = input.check(emitted + 1, pts + 1, trial);
            assert!(early.is_err());
            // This is a valid packet that contradicts the requested depth.
            assert_eq!(super::super::open_error(1, early.unwrap_err()).unwrap()["code"], "unsupported");
            for other in [Trial::Off, Trial::Control, Trial::Spatial, Trial::Temporal] {
                input.check(emitted + 1, pts + 1, other).unwrap();
            }
            input.draining.store(true, Ordering::Release);
            let last = input.started.load(Ordering::Acquire);
            input.check(last, last as i64 - 1, trial).unwrap();
            let extra = input.check(last + 1, last as i64 - 1, trial);
            assert!(extra.is_err());
            assert_eq!(super::super::open_error(1, extra.unwrap_err()).unwrap()["code"], "encoder");
            assert!(input.check(last, last as i64, trial).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_signal_death_upgrades_a_pipe_error_to_a_crash() {
        use std::os::unix::process::ExitStatusExt;
        let classify = |raw| exit_error(ExitStatus::from_raw(raw), io::ErrorKind::BrokenPipe.into()).kind();
        assert_eq!(classify(1 << 8), io::ErrorKind::BrokenPipe);
        assert_eq!(classify(9), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn a_rejected_packet_ends_preroll_even_if_the_picture_writer_is_stuck() {
        let (_writer, written) = mpsc::channel();
        let (reader, output) = mpsc::channel();
        reader.send(Ok(Some(Packet { bytes: vec![1], pts: 0, dts: 0 }))).unwrap();
        let mut pending = 0..3;
        let by = Instant::now() + Duration::from_secs(1);
        let error = probe_write(&written, &output, &ReaderEnd::default(), by, &mut pending, |_, _| Err(invalid("not an IDR"))).unwrap_err();
        assert_eq!(error.to_string(), "not an IDR");
    }

    #[test]
    fn nvenc_trial_transport_corruption_cannot_seed_a_control_retry_or_refusal_cache() {
        let header = "#tb 0: 1/30\n#codec_id 0: h264\n#dimensions 0: 128x128\n";
        let payload = [1u8, 2, 3];
        for descriptor in ["1,0,0,1,3,0x000a0006\n", "0,0,0,1,3,0x000a0007\n"] {
            let meta = format!("{header}{descriptor}");
            for trial in [Trial::Control, Trial::Spatial, Trial::Temporal, Trial::Lookahead, Trial::Lookahead3, Trial::TemporalLookahead] {
                let mut stream = Packets::new(meta.as_bytes(), payload.as_slice(), false);
                let next = read_packet(&mut stream, [128, 128], [30, 1], "h264", trial);
                let terminal = ReaderEnd::default();
                assert!(terminal.observe(&next));
                // Either the early terminal signal or the FIFO may win the race.
                for error in [terminal.check().unwrap_err(), next.unwrap_err()] {
                    assert_eq!(super::super::open_error(1, error).unwrap()["code"], "encoder");
                }
            }
        }
    }

    #[test]
    fn malformed_packet_after_the_checked_prefix_beats_a_ready_write_without_consuming_the_tail() {
        let header = b"#tb 0: 1/30\n#codec_id 0: h264\n#dimensions 0: 128x128\n0,0,0,1,3,0x000a0006\n0,1,1,1,3,0x000a0006\n";
        let third = b"0,2,2,1,3,0x000a0006\n";
        let exercise = |suffix: &[u8], payload: &[u8], kind| {
            let meta = [header.as_slice(), suffix].concat();
            let data = [&[1, 2, 3, 1, 2, 3][..], payload].concat();
            let mut packets = Packets::new(meta.as_slice(), data.as_slice(), false);
            let (reader, output) = mpsc::channel();
            let (writer, written) = mpsc::channel();
            let terminal = ReaderEnd::default();
            for _ in 0..2 {
                let packet = packets.next([128, 128], [30, 1], "h264");
                assert!(!terminal.observe(&packet));
                reader.send(packet).unwrap();
            }
            let failure = packets.next([128, 128], [30, 1], "h264");
            assert!(terminal.observe(&failure));
            reader.send(failure).unwrap();
            writer.send(Ok(Some(vec![42]))).unwrap();
            let by = Instant::now() + Duration::from_secs(1);
            let mut pending = 0..1;
            let err = probe_write(&written, &output, &terminal, by, &mut pending, |_, packet| {
                assert_eq!(packet.pts, 0);
                Ok(())
            })
            .unwrap_err();
            assert_eq!(err.kind(), kind);
            assert!(pending.is_empty());
            assert_eq!(output.try_recv().unwrap().unwrap().unwrap().pts, 1);
        };
        exercise(&[], &[], io::ErrorKind::UnexpectedEof);
        // Keep the two valid packets on stream zero. A stream switch must
        // fail at the third packet without consuming the queued second one.
        exercise(b"1,2,2,1,3,0x000a0006\n", &[1, 2, 3], io::ErrorKind::InvalidData);
        for cut in 1..third.len() {
            exercise(&third[..cut], &[1, 2, 3], io::ErrorKind::InvalidData);
        }
        for cut in 0..3 {
            exercise(third, &[1, 2, 3][..cut], io::ErrorKind::UnexpectedEof);
        }
        for bit in 0..24 {
            let mut bytes = [1, 2, 3];
            bytes[bit / 8] ^= 1 << (bit % 8);
            exercise(third, &bytes, io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn delayed_probe_checks_resume_in_order_and_leave_the_drain_tail_queued() {
        let (writer, written) = mpsc::channel();
        let (reader, output) = mpsc::channel();
        let by = Instant::now() + Duration::from_secs(5);
        let mut pending = 0..3;
        let mut seen = Vec::new();
        for batch in [0..0, 0..1, 1..4] {
            for pts in batch {
                reader.send(Ok(Some(Packet { bytes: vec![1], pts, dts: pts }))).unwrap();
            }
            writer.send(Ok(Some(vec![4, 5]))).unwrap();
            let returned = probe_write(&written, &output, &ReaderEnd::default(), by, &mut pending, |index, packet| {
                seen.push((index, packet.pts));
                Ok(())
            })
            .unwrap();
            assert_eq!(returned, [4, 5]);
        }
        assert_eq!(seen, [(0, 0), (1, 1), (2, 2)]);
        assert_eq!(output.try_recv().unwrap().unwrap().unwrap().pts, 3);
    }

    #[test]
    fn vbr_preserves_average_and_cbr_removes_peak_headroom() {
        for api in ["qsv", "nvenc", "vaapi", "amf", "mf"] {
            for mode in [Rate::Vbr, Rate::Cbr] {
                let mut command = Command::new("ffmpeg");
                let target = 12345;
                mode.apply(&mut command, api, target);
                let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                let kbps = |name: &str| args.windows(2).find(|pair| pair[0] == name).map(|pair| pair[1].strip_suffix('k').unwrap().parse::<u32>().unwrap());
                let peak = kbps("-maxrate:v").unwrap();
                assert_eq!(kbps("-b:v"), Some(target));
                assert_eq!(kbps("-bufsize:v"), Some(peak));
                match mode {
                    Rate::Vbr => {
                        assert!(peak > target);
                        assert_eq!(kbps("-minrate:v"), None);
                    }
                    Rate::Cbr => {
                        assert_eq!(peak, target);
                        assert_eq!(kbps("-minrate:v"), Some(target));
                    }
                }
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod matrix_tests {
    use super::*;
    use crate::provider::{FORMATS, Surface};

    #[test]
    fn d3d12_keeps_depth_and_refuses_conflicting_rate_or_reorder_requests() {
        let mut install = Install {
            modes: Modes::Default,
            mf_compact: false,
            tail: None,
            api: "d3d12va",
            rate: Rate::Vbr,
            trial: Trial::Off,
            intel_trial: None,
            reorder: false,
            file: File::open(std::env::current_exe().unwrap()).unwrap(),
            node: None,
        };
        for (codec, profile, depth) in FORMATS {
            let mut plan: Open = serde_json::from_value(json!({
                "job":1,"device":"d3d12va","codec":codec,"profile":profile,"bit_depth":depth,
                "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":18000,"keyint":60,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[]
            }))
            .unwrap();
            for rate in [Rate::Vbr, Rate::Cbr] {
                install.rate = rate;
                install.modes = Modes::Bitrate;
                let cmd = install.command(&plan, Trial::Off).unwrap();
                let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
                let option = |name: &str| args.windows(2).find(|v| v[0] == name).unwrap()[1];
                assert_eq!(option("-pixel_format"), if depth == 10 { "p010le" } else { "nv12" });
                assert_eq!(option("-c:v"), format!("{}_d3d12va", plan.codec_name()));
                assert_eq!(option("-vf"), "hwupload,format=d3d12");
                assert_eq!(option("-b:v") == option("-maxrate:v"), option("-rc_mode") == "CBR");
                assert_eq!(option("-rc_mode"), if matches!(rate, Rate::Cbr) { "CBR" } else { "VBR" });
            }
            plan.hevc_cqp = Some(23);
            plan.bitrate_kbps = 0;
            assert!(install.command(&plan, Trial::Off).is_err());
            install.modes = Modes::Default;
            install.rate = Rate::Vbr;
            let result = install.command(&plan, Trial::Off);
            if codec == Codec::H264 {
                assert!(result.is_err());
            } else {
                let cmd = result.unwrap();
                let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
                assert!(args.windows(2).any(|v| v == ["-qp:v", "23"]));
                assert!(!args.contains(&"-maxrate:v"));
                install.reorder = true;
                assert!(install.command(&plan, Trial::Off).is_err());
                install.reorder = false;
            }
        }
    }

    #[test]
    fn nvenc_clones_the_last_uploaded_movie_frame_after_the_unmodified_intro() {
        let tail = Tail::new(300, 282).unwrap();
        let install = Install {
            modes: Modes::Bitrate,
            mf_compact: false,
            tail: Some(tail),
            api: "nvenc",
            rate: Rate::Vbr,
            trial: Trial::Off,
            intel_trial: None,
            reorder: false,
            file: File::open(std::env::current_exe().unwrap()).unwrap(),
            node: None,
        };
        for (codec, profile, depth) in FORMATS {
            let plan: Open = serde_json::from_value(json!({
                "job":1,"device":"nvenc","codec":codec,"profile":profile,"bit_depth":depth,
                "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":18000,"keyint":60,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[]
            }))
            .unwrap();
            let cmd = install.command(&plan, Trial::Off).unwrap();
            let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            let filter = args.windows(2).find(|pair| pair[0] == "-vf").unwrap()[1];
            let (upload, pad) = filter.split_once(',').unwrap();
            assert!(upload.starts_with("hwupload_cuda="));
            assert!(pad.contains("start_mode=clone") && pad.contains("stop_mode=clone"));
            let count = |prefix: &str| pad.split(':').find_map(|s| s.strip_prefix(prefix)).unwrap().parse::<u64>().unwrap();
            assert_eq!(count("tpad=start=") + install.probe_inputs(&plan), install.preroll());
            assert_eq!(count("stop=") + tail.inputs(), tail.frames);
            assert!(install.probe_inputs(&plan) + tail.inputs() < (install.preroll() + tail.frames) / 10);
        }
    }

    #[test]
    fn vaapi_hold_expands_only_the_final_uploaded_picture_and_requires_an_exact_count() {
        for count in ["0", "1", "601", "-1", "2,scale=1", "999999999999999999999"] {
            assert!(hold_length("vaapi", Some(&format!("--vaapi-hold={count}")), false).is_err());
        }
        let arg = Some("--vaapi-hold=120");
        assert!(hold_length("mf", arg, false).is_err());
        assert!(hold_length("vaapi", arg, true).is_err());
        assert!(hold_length("vaapi", Some("--mf-hold=120"), false).is_err());
        for count in [2, 120, 600] {
            let selector = format!("--vaapi-hold={count}");
            let install = Install {
                modes: Modes::Bitrate,
                mf_compact: false,
                tail: hold_length("vaapi", Some(&selector), false).unwrap().map(|n| Tail::new(n, n).unwrap()),
                api: "vaapi",
                rate: Rate::Vbr,
                trial: Trial::Off,
                intel_trial: None,
                reorder: false,
                file: File::open(std::env::current_exe().unwrap()).unwrap(),
                node: Some("/dev/dri/renderD128".into()),
            };
            for (codec, profile, depth) in FORMATS {
                let mut plan: Open = serde_json::from_value(json!({
                    "job":1,"device":"vaapi","codec":codec,"profile":profile,"bit_depth":depth,
                    "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":12000,"keyint":60,
                    "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[]
                }))
                .unwrap();
                assert!(install.command(&plan, Trial::Off).is_err());
                plan.vaapi_queue = crate::provider::vaapi::Queue::negotiate(&plan, false, Some(std::ffi::OsStr::new("2"))).unwrap();
                let command = install.command(&plan, Trial::Off).unwrap();
                let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
                let filter = args.windows(2).find(|p| p[0] == "-vf").unwrap()[1];
                let mut stages = filter.split(',');
                assert!(stages.next().unwrap().starts_with("hwupload="));
                assert_eq!(install.probe_inputs(&plan), 1);
                assert_eq!(stages.next().unwrap(), format!("loop=loop={}:size=1:start=0", install.preroll() - 1));
                assert_eq!(stages.next().unwrap(), format!("tpad=start_mode=clone:stop_mode=clone:stop={}", count - 1));
                assert!(stages.next().is_none());
            }
        }
    }

    #[test]
    fn vaapi_surface_modes_loop_one_upload_and_bind_rate_to_profile() {
        use crate::provider::vaapi::Queue;
        for (preset, power) in [("lp1", "1"), ("std7", "0")] {
            for control in ["cqp", "vbr"] {
                let name = format!("surface-{preset}-{control}");
                let modes = Modes::parse(&name, "vaapi", true, false, Rate::Vbr, false).unwrap();
                let install = Install {
                    modes,
                    mf_compact: false,
                    tail: None,
                    api: "vaapi",
                    rate: Rate::Vbr,
                    trial: Trial::Off,
                    intel_trial: None,
                    reorder: false,
                    file: File::open(std::env::current_exe().unwrap()).unwrap(),
                    node: Some("/dev/dri/renderD128".into()),
                };
                for (codec, profile, depth) in FORMATS {
                    let fixed = control == "cqp";
                    let mut plan: Open = serde_json::from_value(json!({
                        "job":1,"device":"vaapi","codec":codec,"profile":profile,"bit_depth":depth,
                        "width":1920,"height":1080,"rate":[30,1],"bitrate_kbps":if fixed {0} else {12000},
                        "hevc_cqp":fixed.then_some(23),"keyint":60,
                        "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                        "slots":[{"in":{"offset":0,"len":1},"out":{"offset":1,"len":4096}}]
                    }))
                    .unwrap();
                    let len = plan.picture_len();
                    plan.slots[0].input.len = len;
                    plan.slots[0].out.offset = len;
                    assert!(install.command(&plan, Trial::Off).is_err());
                    plan.vaapi_queue = Queue::negotiate(&plan, false, Some(std::ffi::OsStr::new("2"))).unwrap();
                    let allowed = !fixed || codec == Codec::Hevc;
                    assert_eq!(plan.validate("vaapi", len + 4096).is_ok(), allowed);
                    assert_eq!(modes.controls(codec).contains(&if fixed { "hevc_cqp" } else { "bitrate" }), allowed);
                    let command = install.command(&plan, Trial::Off);
                    assert_eq!(command.is_ok(), allowed);
                    if let Ok(command) = command {
                        let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
                        let arg = |key: &str| args.windows(2).find(|p| p[0] == key).unwrap()[1];
                        let (upload, repeat) = arg("-vf").split_once(',').unwrap();
                        assert!(upload.starts_with("hwupload=extra_hw_frames="));
                        assert_eq!(repeat, format!("loop=loop={}:size=1:start=0", install.preroll() - 1));
                        assert_eq!(install.probe_inputs(&plan), 1);
                        assert_eq!(arg("-low_power"), power);
                        assert_eq!(arg("-compression_level:v"), &preset[preset.len() - 1..]);
                        assert_eq!(arg("-pixel_format"), if depth == 10 { "p010le" } else { "nv12" });
                        assert_eq!(arg("-rc_mode"), if fixed { "CQP" } else { "VBR" });
                        assert_eq!(modes.label().as_deref(), Some(name.as_str()));
                    }
                }
            }
        }
    }

    #[test]
    fn cq_expands_only_the_static_prefix_and_keeps_the_movie_boundary() {
        let install = Install {
            modes: Modes::Default,
            mf_compact: false,
            tail: None,
            api: "nvenc",
            rate: Rate::Vbr,
            trial: Trial::Off,
            intel_trial: None,
            reorder: false,
            file: File::open(std::env::current_exe().unwrap()).unwrap(),
            node: None,
        };
        for (profile, depth) in [("main", 8), ("main10", 10)] {
            let mut plan: Open = serde_json::from_value(json!({
                "job":1,"device":"nvenc","codec":"hevc","profile":profile,"bit_depth":depth,
                "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":0,"keyint":60,
                "nvenc_cq":{"quality":19,"peak_kbps":35000},
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[]
            }))
            .unwrap();
            let cmd = install.command(&plan, Trial::Off).unwrap();
            let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            let arg = |key: &str| args.windows(2).find(|p| p[0] == key).map(|p| p[1]).unwrap();
            let filter = arg("-vf");
            let copies = filter.split(':').next().unwrap().strip_prefix("tpad=start=").unwrap().parse::<u64>().unwrap();
            assert!(filter.contains("start_mode=clone"));
            assert_eq!(install.probe_inputs(&plan), 1);
            assert_eq!(copies + 1, install.preroll());
            assert!(arg("-force_key_frames").contains(&format!("gte(n,{})", copies + 1)));
            assert_eq!((arg("-rc"), arg("-cq"), arg("-b:v"), arg("-maxrate:v")), ("vbr", "19", "0", "35000k"));
            assert!(!args.contains(&"-qp"));
            plan.nvenc_cq = None;
            plan.bitrate_kbps = 12000;
            assert_eq!(install.probe_inputs(&plan), install.preroll());
            assert!(!install.command(&plan, Trial::Off).unwrap().get_args().any(|s| s == "-vf"));
        }
    }

    #[test]
    fn advertised_modes_match_actual_commands_on_both_depths() {
        let mut cases = vec![("amf", "speed".to_string()), ("amf", "balanced".into()), ("amf", "quality".into())];
        for level in 1..=7 {
            for power in ["lp", "std"] {
                cases.push(("qsv", format!("{power}{level}")));
            }
        }
        for (api, preset) in cases {
            for (prefix, mode) in [("", "vbr"), ("", "cqp"), ("clone-", "vbr"), ("clone-", "cqp"), ("b1-", "vbr")] {
                let name = format!("{prefix}{preset}-{mode}");
                let reorder = prefix == "b1-";
                let modes = Modes::parse(&name, api, api == "qsv", reorder, Rate::Vbr, false).unwrap();
                let install = Install {
                    modes,
                    mf_compact: false,
                    tail: None,
                    api,
                    rate: Rate::Vbr,
                    trial: Trial::Off,
                    intel_trial: None,
                    reorder,
                    file: File::open(std::env::current_exe().unwrap()).unwrap(),
                    node: (api == "qsv").then(|| "/dev/dri/renderD128".into()),
                };
                for (codec, profile, depth) in FORMATS {
                    let mut plan: Open = serde_json::from_value(json!({
                        "job":1,"device":api,"codec":codec,"profile":profile,"bit_depth":depth,
                        "width":3840,"height":2160,"rate":[60000,1001],"bitrate_kbps":12000,"keyint":60,
                        "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                        "slots":[{"in":{"offset":0,"len":1},"out":{"offset":1,"len":4096}}]
                    }))
                    .unwrap();
                    let len = plan.picture_len();
                    plan.slots[0].input.len = len;
                    plan.slots[0].out.offset = len;
                    for fixed in [false, true] {
                        plan.hevc_cqp = fixed.then_some(23);
                        plan.bitrate_kbps = if fixed { 0 } else { 12000 };
                        let cmd = install.command(&plan, Trial::Off);
                        let allowed = (mode == "cqp") == fixed && (!fixed || codec == Codec::Hevc);
                        assert_eq!(cmd.is_ok(), allowed, "{api}-{name} {profile:?} fixed={fixed}");
                        assert_eq!(modes.controls(codec).contains(&if fixed { "hevc_cqp" } else { "bitrate" }), allowed);
                        if !allowed {
                            continue;
                        }
                        plan.validate(api, len + 4096).unwrap();
                        let cmd = cmd.unwrap();
                        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
                        let arg = |key: &str| args.windows(2).find(|p| p[0] == key).map(|p| p[1]);
                        assert_eq!(arg("-pixel_format"), Some(if matches!(Surface::for_depth(depth), Surface::P010le) { "p010le" } else { "nv12" }));
                        let filter = arg("-vf").unwrap_or_default();
                        if prefix != "clone-" {
                            assert!(!filter.contains("tpad"));
                            assert_eq!(install.probe_inputs(&plan), install.preroll());
                        } else {
                            let copies = filter.split(':').next().unwrap().strip_prefix("tpad=start=").unwrap().parse::<u64>().unwrap();
                            assert!(filter.contains("start_mode=clone"));
                            assert_eq!(install.probe_inputs(&plan), 1);
                            assert_eq!(copies + install.probe_inputs(&plan), install.preroll());
                        }
                        assert_eq!(filter.contains("hwupload"), api == "qsv");
                        assert_eq!(arg("-bf"), Some(if reorder { "1" } else { "0" }));
                        if reorder {
                            assert_eq!(arg("-avoid_negative_ts"), Some("disabled"));
                            assert_eq!(install.preroll(), DELAY + 4);
                            if api == "amf" {
                                assert_eq!(arg("-usage"), Some("transcoding"));
                            }
                        }
                        assert_eq!(arg("-b:v"), Some(if fixed { "0" } else { "12000k" }));
                        assert_eq!(arg("-maxrate:v"), (!fixed).then_some("24000k"));
                        assert_eq!(arg("-bufsize:v"), arg("-maxrate:v"));
                        assert_eq!(arg("-minrate:v"), None);
                        assert_eq!(install.rate.receipt(&plan)["mode"], mode);
                        assert_eq!(modes.label().as_deref(), Some(name.as_str()));
                        if api == "amf" {
                            assert_eq!(arg("-quality"), Some(preset.as_str()));
                            assert_eq!(arg("-rc"), Some(if fixed { "cqp" } else { "vbr_peak" }));
                            assert_eq!(arg("-qp_i"), fixed.then_some("23"));
                            assert_eq!(arg("-qp_p"), arg("-qp_i"));
                            assert!(arg("-low_power").is_none() && arg("-q:v").is_none());
                        } else {
                            assert_eq!(arg("-low_power"), Some(if preset.starts_with("lp") { "1" } else { "0" }));
                            assert_eq!(arg("-preset:v"), Some(&preset[preset.len() - 1..]));
                            assert_eq!(arg("-q:v"), fixed.then_some("23"));
                            assert!(arg("-rc").is_none() && arg("-quality").is_none());
                            assert!((2..super::DELAY).contains(&arg("-async_depth").unwrap().parse().unwrap()));
                        }
                    }
                }
            }
        }
    }
}
