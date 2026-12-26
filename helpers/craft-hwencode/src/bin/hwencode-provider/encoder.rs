use std::env;
#[cfg(unix)]
use std::fs::File;
use std::io::{BufReader, Write};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use craft_hwencode::{Codec, Profile};
use serde_json::{Value, json};

use super::nvenc::{self, Trial};
use super::packets::{Packet, Packets};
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
            ("vaapi", Self::Vbr) => ["-rc_mode", "VBR"],
            ("vaapi", Self::Cbr) => ["-rc_mode", "CBR"],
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
        "nvenc" => c.args(["-rc", "constqp", "-qp:v", &q]),
        "amf" => c.args(["-rc", "cqp", "-qp_i", &q, "-qp_p", &q]),
        "qsv" => c.args(["-q:v", &q]),
        "vaapi" => c.args(["-rc_mode", "CQP", "-qp:v", &q]),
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
    pub allow_cqp: bool,
    #[cfg(unix)]
    file: File,
    #[cfg(unix)]
    node: Option<String>,
    #[cfg(windows)]
    pub(super) program: super::windows::Program,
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
            Ok("qsv") => "qsv",
            _ => return Err(invalid("select nvenc, amf, qsv, vaapi (Linux) or mf (Windows) explicitly")),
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
        let reorder = match env::var("EFFECTCRAFT_HW_BFRAMES").as_deref() {
            Err(env::VarError::NotPresent) | Ok("0") => false,
            Ok("1") if api != "mf" && matches!(rate, Rate::Vbr) => true,
            _ => return Err(invalid("expected 0 or 1 hardware B-frames, reordering requires VBR and is unavailable on mf")),
        };
        let trial = Trial::parse(env::var_os("EFFECTCRAFT_NVENC_TRIAL").as_deref(), api, rate, reorder)?;
        Ok(Self {
            trial,
            api,
            intel_trial: tuning.map(|value| super::intel::Trial::parse(value, api, intel, reorder)).transpose()?,
            reorder,
            rate,
            // An explicit operator VBR/CBR override excludes fixed QP.
            allow_cqp: api != "mf" && tuning.is_none() && trial == Trial::Off && !reorder && env::var_os("EFFECTCRAFT_HW_RATE").is_none(),
            #[cfg(unix)]
            file,
            #[cfg(unix)]
            node,
            #[cfg(windows)]
            program,
        })
    }

    pub fn forced_probe(&self) -> u64 {
        if self.trial != Trial::Off { nvenc::CUT as u64 } else if self.reorder { 3 } else { 2 }
    }

    pub fn preroll(&self) -> u64 {
        self.forced_probe() + 1 + DELAY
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
            let device = if self.api == "qsv" {
                format!("qsv=hw:hw,child_device={node},child_device_type=vaapi")
            } else {
                format!("vaapi=hw:{node}")
            };
            c.args(["-init_hw_device", &device, "-filter_hw_device", "hw"]);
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
        if self.intel_trial.is_some() && p.bitrate_kbps == 0 {
            return Err(invalid("encoder trial requires a bitrate"));
        }
        let pixels = if p.bit_depth == 10 { "p010le" } else { "nv12" };
        // Fail when an installation cannot consume this format directly.
        c.args(["-noauto_conversion_filters", "-probesize", "32", "-analyzeduration", "1", "-f", "rawvideo", "-pixel_format", pixels]);
        c.args(["-video_size", &format!("{}x{}", p.width, p.height), "-framerate", &format!("{}/{}", p.rate[0], p.rate[1])]);
        c.args(["-i", "pipe:0", "-map", "0:v:0", "-fps_mode", "passthrough"]);
        if self.api == "mf" {
            c.args(["-vf", "hwupload,format=d3d11"]);
        } else if upload {
            c.args(["-vf", "hwupload=extra_hw_frames=16"]);
        }
        c.args(["-c:v", &format!("{codec}_{}", self.api), "-profile:v", profile, "-bf", if self.reorder { "1" } else { "0" }, "-g", &p.keyint.to_string()]);
        if let Some(qp) = p.hevc_cqp {
            if !self.allow_cqp {
                return Err(invalid("fixed QP conflicts with bitrate mode, a tuning trial or picture reordering"));
            }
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
            "mf" => c.args(["-hw_encoding", "1"]),
            "nvenc" if trial != Trial::Off => trial.apply(&mut c, p.codec),
            "nvenc" if self.reorder => c.args(["-gpu", "0", "-forced-idr", "1", "-delay", "3", "-rc-lookahead", "0"]),
            "nvenc" => c.args(["-gpu", "0", "-forced-idr", "1", "-delay", "0", "-zerolatency", "1", "-rc-lookahead", "0"]),
            "qsv" if p.codec == Codec::H264 => c.args(["-async_depth", "1", "-forced_idr", "1", "-look_ahead", "0"]),
            "qsv" => c.args(["-async_depth", "1", "-forced_idr", "1"]),
            "amf" if self.reorder => c.args(["-usage", "transcoding"]),
            "amf" => c.args(["-usage", "lowlatency"]),
            _ => c.args(["-async_depth", "1"]),
        };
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

pub(super) struct Encoder {
    child: Guard,
    input: Option<SyncSender<Vec<u8>>>,
    written: Receiver<Output<Vec<u8>>>,
    output: Receiver<Output<Packet>>,
}

fn receive<T>(rx: &Receiver<Output<T>>, by: Instant) -> Output<T> {
    rx.recv_timeout(by.saturating_duration_since(Instant::now())).map_err(|_| invalid("encoder stopped or stalled"))?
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
        let started = Arc::new(AtomicU64::new(0));
        let writes = started.clone();
        thread::Builder::new().spawn(move || {
            for frame in frames {
                writes.fetch_add(1, Ordering::Release);
                if let Err(e) = stdin.write_all(&frame) {
                    let _ = ack.send(Err(e));
                    return;
                }
                if ack.send(Ok(Some(frame))).is_err() {
                    return;
                }
            }
            drop(stdin);
            let _ = ack.send(Ok(None));
        })?;
        let reorder = install.reorder;
        let (size, rate, codec) = ([p.width, p.height], p.rate, p.codec_name());
        thread::Builder::new().spawn(move || {
            let mut stream = Packets::new(BufReader::new(stderr), stdout, reorder);
            let mut count = 0;
            loop {
                let mut next = stream.next(size, rate, codec);
                if let Ok(Some(packet)) = &next {
                    count += 1;
                    let submitted = started.load(Ordering::Acquire);
                    if count > submitted || packet.pts as u64 >= submitted {
                        next = Err(invalid("unrequested encoder packet"));
                    }
                }
                let end = !matches!(next, Ok(Some(_)));
                if send.send(next).is_err() || end {
                    break;
                }
            }
        })?;
        Ok(Self { child, input: Some(input), written, output })
    }

    pub fn active(&mut self) -> Result<()> {
        if self.child.0.try_wait()?.is_some() {
            return Err(invalid("encoder exited during probe"));
        }
        Ok(())
    }

    pub fn write(&self, frame: Vec<u8>, by: Instant) -> Result<Vec<u8>> {
        self.input.as_ref().ok_or_else(|| invalid("input already closed"))?
            .try_send(frame).map_err(|_| invalid("picture writer unavailable"))?;
        receive(&self.written, by)?.ok_or_else(|| invalid("picture pipe closed early"))
    }

    pub fn packet(&self, by: Instant) -> Result<Packet> {
        receive(&self.output, by)?.ok_or_else(|| invalid("encoder lost pictures"))
    }

    pub fn close_input(&mut self, by: Instant) -> Result<()> {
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
                Some(_) => return Err(invalid("encoder failed on drain")),
                None if Instant::now() >= by => return Err(invalid("encoder did not exit")),
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbr_preserves_average_and_cbr_removes_peak_headroom() {
        for api in ["qsv", "nvenc", "vaapi", "amf", "mf"] {
            for mode in [Rate::Vbr, Rate::Cbr] {
                let mut command = Command::new("ffmpeg");
                let target = 12345;
                mode.apply(&mut command, api, target);
                let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                let kbps = |name: &str| {
                    args.windows(2).find(|pair| pair[0] == name)
                        .map(|pair| pair[1].strip_suffix('k').unwrap().parse::<u32>().unwrap())
                };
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
