use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use craft_frame::VideoFrame;
use craft_media_source::cancel::cancelled;

use super::{Batch, CLOCK, Codec, output};

static BUSY: AtomicBool = AtomicBool::new(false);

/// Never queue behind another source. A stuck pipe or slow reaper continues
/// holding the only credit, even after the requester has fallen back.
pub(super) struct Permit;

impl Permit {
    pub(super) fn acquire() -> Option<Arc<Self>> {
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| Arc::new(Self))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub(super) struct Install {
    executable: File,
    api: &'static str,
    #[cfg(target_os = "linux")]
    device: String,
    #[cfg(target_os = "macos")]
    path: PathBuf,
}

impl Install {
    pub(super) fn load() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        let (api, device) = match env::var("EFFECTCRAFT_HW_DECODE").as_deref() {
            Ok("cuda") => ("cuda", "0".to_owned()),
            Ok("vaapi") => {
                let node = env::var("EFFECTCRAFT_HW_RENDER_NODE").map_err(|_| io::Error::other("missing render node"))?;
                let valid = node.strip_prefix("/dev/dri/renderD").is_some_and(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()));
                if !valid {
                    return Err(io::Error::other("invalid render node"));
                }
                ("vaapi", node)
            }
            _ => return Err(io::Error::other("select vaapi or cuda")),
        };
        #[cfg(target_os = "macos")]
        let api = match env::var("EFFECTCRAFT_HW_DECODE").as_deref() {
            Ok("videotoolbox") => "videotoolbox",
            _ => return Err(io::Error::other("select videotoolbox")),
        };
        let path = PathBuf::from(env::var_os("EFFECTCRAFT_HW_FFMPEG").ok_or_else(|| io::Error::other("missing decoder executable"))?);
        if !path.is_absolute() || path.file_name().is_none_or(|name| name != "ffmpeg") {
            return Err(io::Error::other("expected an absolute path to ffmpeg"));
        }
        let before = path.symlink_metadata()?;
        if !before.is_file() || before.mode() & 0o6022 != 0 || before.mode() & 0o111 == 0 {
            return Err(io::Error::other("expected a protected regular executable"));
        }
        let mut executable = File::open(&path)?;
        let after = executable.metadata()?;
        let mut magic = [0; 4];
        executable.read_exact(&mut magic)?;
        #[cfg(target_os = "linux")]
        let native = magic == *b"\x7fELF";
        // Little-endian 64-bit Mach-O or a universal binary.
        #[cfg(target_os = "macos")]
        let native = matches!(u32::from_be_bytes(magic), 0xcffa_edfe | 0xcafe_babe | 0xcafe_babf);
        if !native || (before.dev(), before.ino(), before.mode()) != (after.dev(), after.ino(), after.mode()) {
            return Err(io::Error::other("expected an unchanged native executable"));
        }
        Ok(Self {
            executable,
            api,
            #[cfg(target_os = "linux")]
            device,
            #[cfg(target_os = "macos")]
            path,
        })
    }

    #[cfg(target_os = "macos")]
    fn program(&self) -> io::Result<Command> {
        // macOS lacks the Linux proc-fd launch path. Detect replacement
        // between batches. As with its libraries, the operator must protect
        // the executable and all parent directories through spawn.
        let pinned = self.executable.metadata()?;
        let current = self.path.symlink_metadata()?;
        if !current.is_file()
            || current.mode() & 0o6022 != 0
            || current.mode() & 0o111 == 0
            || (current.dev(), current.ino()) != (pinned.dev(), pinned.ino())
        {
            return Err(io::Error::other("hardware decoder installation changed"));
        }
        Ok(Command::new(&self.path))
    }

    fn command(&self, batch: Batch) -> io::Result<Command> {
        let format = batch.format;
        // Require a hardware surface as the *input* to hwdownload. No upload
        // filter or implicit conversion can paper over a software decode.
        let codec = match format.codec {
            Codec::Avc => "h264",
            Codec::Hevc => "hevc",
        };
        let pixel = if format.ten { "p010le" } else { "nv12" };
        #[cfg(target_os = "linux")]
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.executable.as_raw_fd()));
        #[cfg(target_os = "macos")]
        let mut cmd = self.program()?;
        cmd.env_clear().env("LC_ALL", "C").current_dir("/");
        cmd.args(["-nostdin", "-v", "quiet", "-nostats", "-xerror", "-max_alloc", "67108864", "-filter_threads", "1", "-noauto_conversion_filters"]);
        #[cfg(target_os = "linux")]
        cmd.args(["-hwaccel", self.api, "-hwaccel_device", &self.device, "-hwaccel_output_format", self.api]);
        #[cfg(target_os = "macos")]
        cmd.args(["-hwaccel", self.api, "-hwaccel_output_format", "videotoolbox_vld"]);
        cmd.args(["-threads:v", "1", "-err_detect", "explode", "-c:v", codec, "-protocol_whitelist", "pipe", "-f", "mov", "-i", "pipe:0"]);
        // Count decoded pictures, preserving PTS. Missing preroll then also
        // drops a wanted frame and fails the count or ordinal check.
        let skip = batch.download - batch.start;
        let filter = if skip == 0 { format!("hwdownload,format={pixel}") } else { format!("trim=start_frame={skip},hwdownload,format={pixel}") };
        cmd.args(["-map", "0:v:0", "-copyts", "-fps_mode", "passthrough", "-vf", &filter]);
        cmd.args(["-c:v", "rawvideo", "-threads:v", "1", "-pix_fmt", pixel, "-enc_time_base", &format!("1:{CLOCK}")]);
        cmd.args(["-f", "tee", "[f=framecrc:flush_packets=1]pipe:2|[f=rawvideo:flush_packets=1]pipe:1"]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        Ok(cmd)
    }

    pub(super) fn decode(&self, batch: Batch, input: Vec<u8>, permit: Arc<Permit>) -> io::Result<Vec<VideoFrame>> {
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut child = Running { child: Some(self.command(batch)?.spawn()?), permit };
        let process = child.child.as_mut().ok_or_else(stopped)?;
        let mut stdin = process.stdin.take().ok_or_else(stopped)?;
        let stdout = process.stdout.take().ok_or_else(stopped)?;
        let stderr = process.stderr.take().ok_or_else(stopped)?;
        // All three pipes must progress independently. A write acknowledgement
        // alone says nothing about pictures delayed until the decoder drains.
        let writer = child.worker(move || stdin.write_all(&input))?;
        let pixels = child.worker(move || output::read(batch, stdout))?;
        let timing = child.worker(move || {
            let mut receipt = Vec::new();
            if stderr.take(65537).read_to_end(&mut receipt)? > 65536 {
                return Err(io::Error::other("oversized hardware receipt"));
            }
            Ok(receipt)
        })?;
        loop {
            if cancelled() {
                return Err(io::Error::other("hardware read cancelled"));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "hardware decode stalled"));
            }
            if let Some(status) = child.child.as_mut().ok_or_else(stopped)?.try_wait()? {
                if !status.success() {
                    return Err(io::Error::other("hardware decoder exited unsuccessfully"));
                }
                if writer.is_finished() && pixels.is_finished() && timing.is_finished() {
                    child.child.take();
                    writer.join().map_err(|_| stopped())??;
                    let pictures = pixels.join().map_err(|_| stopped())??;
                    let receipt = timing.join().map_err(|_| stopped())??;
                    return pictures.verify(batch.format, &receipt);
                }
            }
            thread::sleep(Duration::from_millis(4));
        }
    }
}

fn stopped() -> io::Error {
    io::Error::other("hardware decoder pipe unavailable")
}

struct Running {
    child: Option<Child>,
    permit: Arc<Permit>,
}

impl Running {
    fn worker<T: Send + 'static>(&self, f: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<thread::JoinHandle<io::Result<T>>> {
        let permit = self.permit.clone();
        thread::Builder::new().spawn(move || {
            let _permit = permit;
            f()
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = child.kill();
        // Reap without extending the request's timeout on a stuck driver.
        let permit = self.permit.clone();
        if thread::Builder::new().spawn(move || {
            let _permit = permit;
            let _ = child.wait();
        }).is_err() {
            // If even the reaper cannot start, keep the single credit spent.
            std::mem::forget(self.permit.clone());
            log::warn!("media: could not reap hardware decoder, disabling further hardware reads");
        }
    }
}
