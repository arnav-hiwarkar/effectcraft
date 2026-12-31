use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use craft_frame::VideoFrame;
use craft_media::{ByteSource, isobmff::Mp4File};
use craft_media_source::cancel::cancelled;

use super::{Batch, CLOCK, Codec, native, output, stats};

// One policy for every cursor, including speculative reads. Never wait for
// capacity while holding the source lock.
const MAX_INPUTS_PER_OUTPUT: usize = 4;
static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(env::var("EFFECTCRAFT_HW_DECODE_LEASES").as_deref() == Ok("1"), super::OUTPUT_LIMIT));

#[derive(Default, Clone, Copy)]
struct Usage {
    active: usize,
    bytes: usize,
    peak_bytes: usize,
    admitted: u64,
    busy: u64,
    over_budget: u64,
    poor_ratio: u64,
    disabled: bool,
}

struct Pool {
    enabled: bool,
    budget: usize,
    usage: Mutex<Usage>,
}

impl Pool {
    fn new(enabled: bool, budget: usize) -> Self {
        Self { enabled, budget, usage: Mutex::default() }
    }

    fn reserve(&'static self, batch: Batch) -> Result<Arc<Permit>, &'static str> {
        let inputs = batch.end - batch.start;
        let outputs = batch.retained().len();
        // Bound in-flight payload, including fragment framing, downloaded
        // preroll and helper slack. Driver-private allocations are unknown.
        let bytes = super::FRAGMENT_LIMIT + (batch.downloads().len() + extra_surfaces(batch)) * batch.format.bytes();
        let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        let slots = if self.enabled { 2 } else { 1 };
        let result = if usage.disabled || usage.active >= slots {
            usage.busy += 1;
            Err("permit_busy")
        } else if self.enabled && inputs > MAX_INPUTS_PER_OUTPUT * outputs {
            usage.poor_ratio += 1;
            Err("permit_ratio")
        } else if self.enabled && bytes > self.budget - usage.bytes {
            usage.over_budget += 1;
            Err("permit_budget")
        } else {
            usage.active += 1;
            usage.bytes += bytes;
            usage.peak_bytes = usage.peak_bytes.max(usage.bytes);
            usage.admitted += 1;
            Ok(Arc::new(Permit { pool: self, bytes }))
        };
        let snapshot = *usage;
        drop(usage);
        if self.enabled {
            log::debug!(
                "media: hw_decode lease={} inputs={inputs} retained={outputs} requested_bytes={bytes} active={} bytes={} peak_bytes={} admitted={} busy={} over_budget={} poor_ratio={}",
                result.as_ref().err().copied().unwrap_or("admitted"),
                snapshot.active,
                snapshot.bytes,
                snapshot.peak_bytes,
                snapshot.admitted,
                snapshot.busy,
                snapshot.over_budget,
                snapshot.poor_ratio
            );
        }
        result
    }
}

/// A stuck pipe or slow reaper retains both the slot and its byte charge.
pub(super) struct Permit {
    pool: &'static Pool,
    bytes: usize,
}

impl Permit {
    pub(super) fn acquire(batch: Batch) -> Result<Arc<Self>, &'static str> {
        POOL.reserve(batch)
    }

    fn disable_pool(&self) {
        // No proof of exit. Block every slot, including the second one.
        self.pool.usage.lock().unwrap_or_else(|e| e.into_inner()).disabled = true;
        log::warn!("media: could not reap hardware decoder, disabling further hardware reads");
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut usage = self.pool.usage.lock().unwrap_or_else(|e| e.into_inner());
        usage.active -= 1;
        usage.bytes -= self.bytes;
    }
}

pub(super) struct Install {
    executable: File,
    pub(super) api: &'static str,
    pub(super) pool: bool,
    pub(super) trim_preroll: bool,
    pub(super) sequential_gop: bool,
    // The VideoToolbox helper instead of ffmpeg. Always false off macOS.
    pub(super) native: bool,
    #[cfg(target_os = "linux")]
    device: String,
    #[cfg(any(target_os = "macos", windows))]
    path: PathBuf,
}

// Ask the helper for pipeline slack in addition to its codec reference
// surfaces. It owns and recycles the device pool until the fragment drains.
// This bounds extra *visible* payload, not driver alignment or the DPB.
fn extra_surfaces(batch: Batch) -> usize {
    let ahead = batch.retained().len() - 1;
    ahead.min(4).min((48 << 20) / batch.format.bytes())
}

#[cfg(windows)]
fn windows_executable(path: &std::path::Path) -> io::Result<File> {
    use std::io::{Seek, SeekFrom};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Prefix};

    let local = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
    if !local || !path.is_absolute() || path.file_name().is_none_or(|name| name != "ffmpeg.exe") {
        return Err(io::Error::other("expected an absolute drive path to ffmpeg.exe"));
    }
    // Reject reparse points and deny write/delete sharing for this open
    // decoder. The operator must also protect the installation directories.
    const REPARSE_POINT: u32 = 0x400;
    const FILE_SHARE_READ: u32 = 1;
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other("expected a regular decoder executable"));
    }
    let mut file = File::options().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]);
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut signature = [0; 4];
    file.read_exact(&mut signature)?;
    if !header.starts_with(b"MZ") || signature != *b"PE\0\0" {
        return Err(io::Error::other("expected a Windows PE executable"));
    }
    Ok(file)
}

impl Install {
    // VideoToolbox retains its larger synchronous forward windows. Reusing
    // verified host planes there needs neither a worker nor extra surfaces.
    pub(super) fn prefetch(&self) -> bool {
        self.pool && !cfg!(target_os = "macos")
    }

    pub(super) fn load() -> io::Result<Self> {
        let pool = env::var("EFFECTCRAFT_HW_PREFETCH").as_deref() == Ok("1");
        #[cfg(windows)]
        let api = match env::var("EFFECTCRAFT_HW_DECODE").as_deref() {
            Ok("d3d11va") => "d3d11va",
            _ => return Err(io::Error::other("select d3d11va")),
        };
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
        let (api, native) = match env::var("EFFECTCRAFT_HW_DECODE").as_deref() {
            Ok("videotoolbox") => ("videotoolbox", false),
            Ok("videotoolbox-native") => ("videotoolbox-native", true),
            _ => return Err(io::Error::other("select videotoolbox or videotoolbox-native")),
        };
        #[cfg(not(target_os = "macos"))]
        let native = false;
        let setting = if native { "EFFECTCRAFT_HW_VT_DECODER" } else { "EFFECTCRAFT_HW_FFMPEG" };
        let path = PathBuf::from(env::var_os(setting).ok_or_else(|| io::Error::other("missing decoder executable"))?);
        #[cfg(windows)]
        let executable = windows_executable(&path)?;
        #[cfg(unix)]
        let executable = {
            let expected = if native { "effectcraft-decoder-videotoolbox" } else { "ffmpeg" };
            if !path.is_absolute() || path.file_name().is_none_or(|name| name != expected) {
                return Err(io::Error::other(format!("expected an absolute path to {expected}")));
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
            executable
        };
        Ok(Self {
            executable,
            api,
            pool,
            trim_preroll: env::var("EFFECTCRAFT_HW_TRIM_PREROLL").as_deref() == Ok("1"),
            sequential_gop: env::var("EFFECTCRAFT_HW_SEQUENTIAL_GOP").as_deref() == Ok("1"),
            native,
            #[cfg(target_os = "linux")]
            device,
            #[cfg(any(target_os = "macos", windows))]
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
        if !current.is_file() || current.mode() & 0o6022 != 0 || current.mode() & 0o111 == 0 || (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(io::Error::other("hardware decoder installation changed"));
        }
        Ok(Command::new(&self.path))
    }

    // The compressed run as the selected decoder reads it.
    pub(super) fn input(&self, batch: Batch, file: &Mp4File, source: &dyn ByteSource, index: usize) -> Option<Vec<u8>> {
        if self.native { native::input(batch, file, source, index) } else { batch.fragment(file, source, index) }
    }

    fn command(&self, batch: Batch) -> io::Result<Command> {
        #[cfg(target_os = "macos")]
        if self.native {
            // The run's own header replaces every argument.
            let mut cmd = self.program()?;
            cmd.env_clear().env("LC_ALL", "C").current_dir("/");
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            return Ok(cmd);
        }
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
        #[cfg(windows)]
        let mut cmd = {
            // Keep the locked PE handle alive through process creation.
            self.executable.metadata()?;
            let mut cmd = Command::new(&self.path);
            cmd.current_dir(self.path.parent().ok_or_else(stopped)?);
            cmd
        };
        cmd.env_clear().env("LC_ALL", "C");
        #[cfg(unix)]
        cmd.current_dir("/");
        #[cfg(windows)]
        cmd.env("SystemRoot", env::var_os("SystemRoot").ok_or_else(stopped)?);
        cmd.args(["-nostdin", "-v", "quiet", "-nostats", "-xerror", "-max_alloc", "67108864", "-filter_threads", "1", "-noauto_conversion_filters"]);
        #[cfg(target_os = "linux")]
        cmd.args(["-hwaccel", self.api, "-hwaccel_device", &self.device, "-hwaccel_output_format", self.api]);
        #[cfg(target_os = "macos")]
        cmd.args(["-hwaccel", self.api, "-hwaccel_output_format", "videotoolbox_vld"]);
        #[cfg(windows)]
        cmd.args(["-hwaccel", self.api, "-hwaccel_output_format", "d3d11"]);
        if self.prefetch() && extra_surfaces(batch) != 0 {
            cmd.arg("-extra_hw_frames").arg(extra_surfaces(batch).to_string());
        }
        cmd.args(["-threads:v", "1", "-err_detect", "explode", "-c:v", codec, "-protocol_whitelist", "pipe", "-f", "mov", "-i", "pipe:0"]);
        // Count decoded pictures, preserving PTS. Missing preroll then also
        // drops a wanted frame and fails the count or ordinal check.
        let skip = batch.download - batch.start;
        let mut filter = if skip == 0 { String::new() } else { format!("trim=start_frame={skip},") };
        if batch.step > 1 {
            // n starts at zero after trim. Do not rebase PTS. The framecrc
            // verifier requires the original ordinal of each selected frame.
            filter.push_str(&format!(r"select=not(mod(n\,{})),", batch.step));
        }
        filter.push_str(&format!("hwdownload,format={pixel}"));
        cmd.args(["-map", "0:v:0", "-copyts", "-fps_mode", "passthrough", "-vf", &filter]);
        cmd.args(["-c:v", "rawvideo", "-threads:v", "1", "-pix_fmt", pixel, "-enc_time_base", &format!("1:{CLOCK}")]);
        cmd.args(["-f", "tee", "[f=framecrc:flush_packets=1]pipe:2|[f=rawvideo:flush_packets=1]pipe:1"]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        Ok(cmd)
    }

    pub(super) fn decode(&self, batch: Batch, input: Vec<u8>, permit: Arc<Permit>, stop: &AtomicBool) -> io::Result<Vec<VideoFrame>> {
        let interrupted = || cancelled() || stop.load(Ordering::Acquire);
        if interrupted() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut child = Running { child: Some(self.command(batch)?.spawn()?), permit };
        let process = child.child.as_mut().ok_or_else(stopped)?;
        let mut stdin = process.stdin.take().ok_or_else(stopped)?;
        let stdout = process.stdout.take().ok_or_else(stopped)?;
        let stderr = process.stderr.take().ok_or_else(stopped)?;
        // All three pipes must progress independently. A write acknowledgement
        // alone says nothing about pictures delayed until the decoder drains.
        let writer = child.worker(move || stdin.write_all(&input))?;
        let api = self.api;
        let pixels = child.worker(move || output::read_pipe(batch, stdout, api))?;
        let timing = child.worker(move || {
            let mut receipt = Vec::new();
            if stderr.take(65537).read_to_end(&mut receipt)? > 65536 {
                return Err(io::Error::other("oversized hardware receipt"));
            }
            Ok(receipt)
        })?;
        loop {
            if interrupted() {
                return Err(io::ErrorKind::Interrupted.into());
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
                    let verified = if self.native { pictures.verify_native(batch.format, &receipt)? } else { pictures.verify(batch.format, &receipt)? };
                    // Charge the entire verified fragment exactly once, even
                    // when the consumer turns away from a ready prediction.
                    let inputs = (batch.end - batch.start) as u64;
                    stats::decoded(inputs);
                    stats::frames(inputs);
                    log::debug!(
                        "media: hardware fragment verified api={} input_frames={inputs} downloaded_frames={} retained_frames={}",
                        self.api,
                        batch.downloads().len(),
                        verified.len()
                    );
                    return Ok(verified);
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
        if thread::Builder::new()
            .spawn(move || {
                let _permit = permit;
                let _ = child.wait();
            })
            .is_err()
        {
            self.permit.disable_pool();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Batch, Codec, LazyLock, Pool, extra_surfaces};
    use crate::craft_source::hardware::Format;

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn adjacent_render_requests_share_one_verified_download_without_rereading_source() {
        use std::sync::Arc;

        use crate::craft_source::hardware::{Route, isobmff, output, prefetch::Pending};
        use crate::craft_source::tests::generated_h264_movie;
        use craft_frame::PixelData;
        use effectcraft_time::Tick;

        let movie = generated_h264_movie(8, 8, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, ten: false, codec: Codec::Avc };
        let batch = Batch { format, start: 0, download: 4, target: 4, end: 7, step: 1 };
        // Six equal NV12 bytes per ordinal. The two Adler accumulators
        // are the sum of six codes and the sum of their six prefix sums.
        let raw: Vec<_> = batch.downloads().flat_map(|i| [i as u8; 6]).collect();
        let mut receipt = String::from("#tb 0: 1/25\n#codec_id 0: rawvideo\n#dimensions 0: 2x2\n#sar 0: 1/1\n");
        for i in batch.downloads() {
            use std::fmt::Write;
            writeln!(receipt, "0,{i},{i},1,6,0x{:04x}{:04x}", 21 * i, 6 * i).unwrap();
        }
        let pictures = output::read(batch, &raw[..]).unwrap().verify(format, receipt.as_bytes()).unwrap();
        let PixelData::Yuv8 { planes, .. } = &pictures[0].data else { panic!("expected NV12") };
        let first = Arc::downgrade(&planes[0]);
        let pending = Pending::start(batch, false, move |_| Ok(pictures)).unwrap();
        // Neither a compressed source nor a decoder is available for a retry.
        let source = Vec::<u8>::new();
        let install = super::Install {
            executable: tempfile::tempfile().unwrap(),
            api: if cfg!(windows) { "d3d11va" } else { "vaapi" },
            pool: true,
            trim_preroll: false,
            sequential_gop: false,
            native: false,
            #[cfg(target_os = "linux")]
            device: String::new(),
            #[cfg(windows)]
            path: Default::default(),
        };
        let mut route = Route { tried: true, ready: Some((format, Arc::new(install))), pending: Some(pending), ..Route::default() };
        for target in [5, 5, 4, 6] {
            let frame = route.frame(&file, &source, 0, target, 3 * format.bytes(), 3).unwrap().unwrap();
            assert_eq!(frame.pts, Tick::from_units(track.samples[target].pts, i64::from(track.timescale)));
            let PixelData::Yuv8 { planes, .. } = &frame.data else { panic!("expected NV12") };
            assert!(planes.iter().flat_map(|plane| plane.iter()).all(|&code| usize::from(code) == target));
            if target == batch.target {
                assert!(Arc::ptr_eq(&planes[0], &first.upgrade().unwrap()));
            }
            assert!(!route.forward && route.pending.is_none());
        }
        assert_eq!(route.software_requests, 0);
        // A cancelled prediction requests software once. A subsequent hit
        // must still reuse the verified picture without another fallback.
        let next = Batch { target: 7, download: 7, end: 8, ..batch };
        route.pending = Some(Pending::start(next, false, |_| Err(std::io::ErrorKind::Interrupted.into())).unwrap());
        assert!(route.frame(&file, &source, 0, 7, 4 * format.bytes(), 4).unwrap().is_none());
        assert_eq!(route.software_requests, 1);
        let hit = route.frame(&file, &source, 0, 4, 4 * format.bytes(), 4).unwrap().unwrap();
        let PixelData::Yuv8 { planes, .. } = &hit.data else { panic!("expected NV12") };
        assert!(Arc::ptr_eq(&planes[0], &first.upgrade().unwrap()));
        drop(hit);
        assert_eq!(route.software_requests, 1);
        route.clear();
        assert!(first.upgrade().is_none());

        route.pending = Some(Pending::start(next, false, |_| Err(std::io::Error::other("failed prediction"))).unwrap());
        assert!(route.frame(&file, &source, 0, 7, format.bytes(), 1).unwrap().is_none());
        assert!(route.ready.is_none());
        assert_eq!(route.unavailable, Some("disabled_after_error"));
        assert_eq!(route.software_requests, 2);
        assert!(route.frame(&file, &source, 0, 4, format.bytes(), 1).unwrap().is_none());
        assert_eq!(route.software_requests, 3);
    }

    #[test]
    fn surface_slack_tracks_kept_frames_and_precision_instead_of_seek_distance() {
        let format = Format { width: 3840, height: 2160, ten: false, codec: Codec::Hevc };
        let seek = Batch { format, start: 0, target: 59, download: 59, end: 60, step: 1 };
        assert_eq!(extra_surfaces(seek), 0);
        let run = Batch { end: 69, ..seek };
        let deep = Batch { format: Format { ten: true, ..format }, ..run };
        assert!(extra_surfaces(deep) > 0 && extra_surfaces(deep) < extra_surfaces(run));
        assert!(extra_surfaces(deep) * deep.format.bytes() <= extra_surfaces(run) * format.bytes());
        assert_eq!(extra_surfaces(run), extra_surfaces(Batch { start: 59, ..run }));
    }

    fn run() -> Batch {
        Batch { format: Format { width: 1920, height: 1080, ten: false, codec: Codec::Hevc }, start: 0, target: 0, download: 0, end: 8, step: 1 }
    }

    #[test]
    fn leases_share_bytes_until_last_owner_and_reuse_freed_capacity() {
        static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(true, 128 << 20));
        let batch = run();
        let deep = Batch { format: Format { ten: true, ..batch.format }, ..batch };
        let first = POOL.reserve(deep).unwrap();
        let worker = first.clone();
        drop(first);
        assert_eq!(POOL.reserve(batch).err(), Some("permit_budget"));
        drop(worker);
        let a = POOL.reserve(batch).unwrap();
        let b = POOL.reserve(batch).unwrap();
        assert_eq!(POOL.reserve(batch).err(), Some("permit_busy"));
        let peak = a.bytes + b.bytes;
        drop((a, b));
        let usage = *POOL.usage.lock().unwrap();
        assert_eq!((usage.bytes, usage.active, usage.peak_bytes), (0, 0, peak));
        assert_eq!((usage.admitted, usage.over_budget, usage.busy), (3, 1, 1));
    }

    #[test]
    fn admission_counts_only_retained_outputs_even_when_preroll_is_downloaded() {
        static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(true, 128 << 20));
        let batch = Batch { target: 6, ..run() };
        assert!(POOL.reserve(batch).is_ok());
        for costly in [Batch { target: 7, ..batch }, Batch { step: 2, download: 6, ..batch }] {
            assert_eq!(POOL.reserve(costly).err(), Some("permit_ratio"));
        }
        let usage = *POOL.usage.lock().unwrap();
        assert_eq!((usage.poor_ratio, usage.admitted, usage.bytes), (2, 1, 0));
    }

    #[test]
    fn reaper_start_failure_blocks_spare_slots_even_after_release() {
        static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(true, 128 << 20));
        let lease = POOL.reserve(run()).unwrap();
        lease.disable_pool();
        assert!(POOL.reserve(run()).is_err());
        drop(lease);
        assert!(POOL.reserve(run()).is_err());
    }

    #[test]
    fn last_pipe_or_reaper_owns_the_decoder_until_release() {
        static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(false, 0));
        let acquire = || POOL.reserve(Batch { target: 7, ..run() }).ok();
        let request = acquire().unwrap();
        let pipe = request.clone();
        let reaper = request.clone();
        drop(request);
        assert!(acquire().is_none());
        drop(pipe);
        assert!(acquire().is_none());
        drop(reaper);
        assert!(acquire().is_some());
    }
}
