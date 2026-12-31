//! A running video helper and the encode jobs on it. Everything the helper does wrong ends the
//! helper, never EffectCraft: a crash, a hang or a broken reply stops it and fails the export
//! with a message; a refused job ends that job only.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel, sync_channel};
use std::time::{Duration, Instant};

mod fleet;
pub use fleet::{CalibrationWorkload, InstalledCalibration, MIN_PAIR_SPEEDUP, pair_speedup};
mod intel;
mod isolation;
mod patch;
mod pressure;
mod probe;
mod reservation;
mod retained;
mod sparse;
mod surface_time;
mod vt_layout;

use super::check_hello;
use super::jobs::{Jobs, MAX_BYTES_IN_FLIGHT, MAX_FRAMES_IN_FLIGHT, SendError, Verdict};
use super::vt;
use super::wire::{
    Codec, Colour, ColourRange, Device, EncodeOpen, ErrorCode, HELPER_ARG, MAX_LINE, NvencCq, PictureLayout, Region, Slot, SurfaceLayout, VIDEO_VERSION,
    VideoReply, VideoRequest, parse_stdout, request_line,
};
use crate::blocklist;
use crate::frames::Exchange;
use crate::protocol::PROTOCOL_VERSION;

const BLOCK_ID: &str = "effectcraft-helper-video";

/// Parsed replies waiting for us. When it is full the reader waits, then the helper's pipe fills
/// and the helper waits: a helper can't make us hold unlimited memory.
const REPLY_QUEUE: usize = 64;

/// One poll looks at this many late replies at most, so a helper that floods them can't stall it.
const MAX_DROPPED_PER_POLL: usize = 64;

/// How often a wait looks at the user's stop request.
const STOP_POLL: Duration = Duration::from_millis(50);

/// `timeout` from now; one too long to represent is a year.
fn deadline(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or_else(|| now + Duration::from_secs(365 * 24 * 3600))
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// How long the oldest unanswered frame may wait (`EFFECTCRAFT_HELPER_VIDEO_TIMEOUT`), and
    /// how long `cancelled` may take.
    pub frame_timeout: Duration,
    pub load_timeout: Duration,
    pub stop_wait: Duration,
}

impl Default for Options {
    fn default() -> Options {
        let secs = |key: &str, default: u64| {
            let from_env = std::env::var(key).ok().and_then(|v| v.trim().parse().ok()).filter(|s| *s > 0);
            Duration::from_secs(from_env.unwrap_or(default))
        };
        Options {
            frame_timeout: secs("EFFECTCRAFT_HELPER_VIDEO_TIMEOUT", 30),
            load_timeout: secs("EFFECTCRAFT_HELPER_LOAD_TIMEOUT", 600),
            stop_wait: Duration::from_secs(5),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoError {
    /// A job refusal or unsupported settings. This carries no crash strike.
    /// A dedicated export helper may already have been retired.
    Job {
        code: ErrorCode,
        message: String,
    },
    /// Another process bridge in this host owns the hardware session.
    EngineBusy,
    /// The complete live request differs from installed quality evidence.
    Uncalibrated,
    /// This device and driver have repeatedly stopped a named helper.
    DeviceBlocked,
    /// The same plan was recently refused by this device.
    CachedUnsupported,
    /// A recent open on this device exhausted a comparable or larger budget.
    CachedTimeout,
    /// Operator probe policy refused this adapter or plan.
    ProbeDenied,
    /// The helper crashed, hung or broke the protocol and has been stopped.
    Helper(String),
    Request(String),
    /// The user stopped the export; the helper was stopped with it.
    Stopped,
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VideoError::Job { code, message } => write!(f, "the video encoder refused the job ({code:?}): {message}"),
            VideoError::Helper(why) | VideoError::Request(why) => f.write_str(why),
            VideoError::Uncalibrated => f.write_str("no matching hardware quality calibration"),
            VideoError::EngineBusy => f.write_str("hardware video bridge already reserved"),
            VideoError::DeviceBlocked => f.write_str("video device blocked after repeated helper failures, retry in Settings"),
            VideoError::CachedUnsupported => f.write_str("video probe recently refused these settings as unsupported"),
            VideoError::CachedTimeout => f.write_str("video probe recently timed out with these settings"),
            VideoError::ProbeDenied => f.write_str("video probe denied by operator policy"),
            VideoError::Stopped => f.write_str("stopped"),
        }
    }
}

impl std::error::Error for VideoError {}

pub struct EncodeParams {
    pub device: String,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub rate: [u32; 2],
    pub bitrate_kbps: u32,
    /// Experimental hardware-only quality point. Mutually exclusive with a positive bitrate.
    pub vt_quality_permille: Option<u16>,
    /// HEVC `main10` selects 10-bit input. All other supported profiles use 8 bits.
    pub profile: String,
    pub keyint: u32,
    pub colour: Colour,
}

/// An 8-bit 4:2:0 picture, planes tightly packed (`width × height`, then two `width/2 × height/2`).
pub struct Picture<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
}

enum Input<'a> {
    Eight([&'a [u8]; 3]),
    Ten([&'a [u16]; 3]),
    Surface(&'a [u8]),
    Repeat(u64),
    Patch { previous: u64, bytes: &'a [u8], changes: patch::Changes },
}

// The length check in validate precedes this scan. OR preserves every
// invalid bit and keeps the validity branch out of the hot loop. Bound
// the work before rejecting malformed input to one more 64 KiB block.
fn valid_p010(bytes: &[u8]) -> bool {
    if !bytes.len().is_multiple_of(2) {
        return false;
    }
    bytes.chunks(64 * 1024).all(|block| {
        let (words, tail) = block.as_chunks::<8>();
        let bits = words.iter().fold(0u64, |bits, &word| bits | u64::from_le_bytes(word));
        bits & 0x003f_003f_003f_003f == 0 && tail.as_chunks::<2>().0.iter().all(|word| word[0] & 0x3f == 0)
    })
}

fn valid_planar_ten(samples: &[u16]) -> bool {
    samples.chunks(32 * 1024).all(|block| block.iter().fold(0u16, |bits, &sample| bits | sample) <= 1023)
}

impl Input<'_> {
    fn validate(&self, state: &JobState) -> Result<(), VideoError> {
        let layout = state.picture;
        let (depth, lengths) = match self {
            Self::Eight(data) => (8, data.map(|p| p.len() as u64)),
            Self::Ten(data) => (10, data.map(|p| p.len() as u64)),
            Self::Repeat(previous) => {
                return if state.previous_surface.or(state.previous_planar) == Some(*previous) {
                    Ok(())
                } else {
                    Err(VideoError::Request("no matching retained surface".into()))
                };
            }
            Self::Patch { previous, bytes, changes } => {
                if !state.surface_patch || state.previous_surface != Some(*previous) || bytes.len() as u64 != layout.len {
                    return Err(VideoError::Request("no matching surface for patch".into()));
                }
                // Unchanged words came from a validated surface. Recheck
                // every changed word, including the final chroma pair.
                if layout.surface_layout() == SurfaceLayout::P010le {
                    for &[lo, hi] in &changes.spans {
                        let part = bytes.get(lo as usize..hi as usize).ok_or_else(|| VideoError::Request("invalid patch extent".into()))?;
                        if part.as_chunks::<2>().0.iter().any(|word| word[0] & 0x3f != 0) {
                            return Err(VideoError::Request("a P010LE patch has nonzero low six bits".into()));
                        }
                    }
                }
                return Ok(());
            }
            Self::Surface(bytes) => {
                let format = layout.surface_layout();
                if !state.surface {
                    return Err(VideoError::Request(format!("this video job did not negotiate {} input", format.name())));
                }
                if bytes.len() as u64 != layout.len {
                    return Err(VideoError::Request(format!("{} input needs {} bytes, got {}", format.name(), layout.len, bytes.len())));
                }
                if format == SurfaceLayout::P010le && !valid_p010(bytes) {
                    return Err(VideoError::Request("a P010LE sample has nonzero low six bits".into()));
                }
                return Ok(());
            }
        };
        if depth != layout.bit_depth {
            return Err(VideoError::Request(format!("the video job requires {}-bit samples", layout.bit_depth)));
        }
        if lengths != layout.samples() {
            return Err(VideoError::Request("the picture does not match the job's size".into()));
        }
        if let Self::Ten(data) = self
            && !data.iter().all(|plane| valid_planar_ten(plane))
        {
            return Err(VideoError::Request("a 10-bit sample is outside 0..=1023".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum HevcRate {
    Fixed(u8),
    Target(NvencCq),
}

/// Rate request prepared by the operator's bridge. This is not a driver measurement.
#[derive(serde::Deserialize)]
pub struct BridgeReceipt {
    // Part of the original encode.opened envelope. Keep the binding when
    // the parsed receipt is consulted again for the exchange layout.
    job: u64,
    live_probe: Option<probe::LiveProbe>,
    #[serde(default, deserialize_with = "super::wire::nvenc_object")]
    nvenc_trial: Option<probe::NvencTrial>,
    #[serde(default, deserialize_with = "super::wire::nvenc_object")]
    nvenc_cq_probe: Option<probe::CqEvidence>,
    #[serde(default, deserialize_with = "super::wire::nvenc_object")]
    nvenc_tail: Option<probe::NvencTail>,
    provider: String,
    profile: String,
    bit_depth: u8,
    probe_frames: u32,
    flush_reuse_bytes: Option<u64>,
    d3d11va_verified_frames: Option<u32>,
    mf_b_pts: Option<i64>,
    #[serde(default, deserialize_with = "probe::named_object")]
    mf_compact: Option<probe::CompactProbe>,
    /// Optional operator-selected speed trial. Effective settings are unknown.
    pub requested_intel: Option<String>,
    #[serde(default, rename = "applied_intel")]
    _applied_intel: (),
    #[serde(default, rename = "intel_readback")]
    _intel_readback: (),
    requested_mode: Option<String>,
    #[serde(default)]
    surface_patch_v1: bool,
    #[serde(default)]
    planar_repeat_v1: bool,
    #[serde(default, deserialize_with = "probe::named_object")]
    picture_capabilities_v1: Option<retained::Capabilities>,
    #[serde(default, deserialize_with = "probe::named_object")]
    requested_vaapi: Option<probe::VaapiQueue>,
    probe_inputs: Option<u32>,
    requested_rate: BridgeRate,
    // Legacy pipes omit these fields. New pipes must explicitly report unknown
    // when present. A non-null claim requires an independent verification path.
    #[serde(default, rename = "applied_rate")]
    _applied_rate: (),
    #[serde(default, rename = "rate_readback")]
    _rate_readback: (),
    cqp_probe: Option<[String; 3]>,
    b1_probe: Option<[(i64, i64, String); 4]>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgeRate {
    mode: String,
    average_kbps: u32,
    peak_kbps: u32,
    buffer_kbits: u32,
    driver_readback: bool,
    hevc_cqp: Option<u8>,
    #[serde(default, deserialize_with = "super::wire::nvenc_object")]
    nvenc_cq: Option<NvencCq>,
}

impl BridgeReceipt {
    fn matches_session(&self, api: &str, profile: &str, depth: u8) -> bool {
        self.provider.eq_ignore_ascii_case(api)
            && self.profile == profile
            && self.bit_depth == depth
            && (3..=128).contains(&self.probe_frames)
            && !self.requested_rate.driver_readback
    }

    fn vaapi_hold(&self) -> Option<u64> {
        self.requested_vaapi.as_ref()?.hold_frames
    }

    fn matches_cqp(&self, api: &str, profile: &str, depth: u8, qp: u8) -> bool {
        let rate = &self.requested_rate;
        self.matches_session(api, profile, depth)
            && self.vaapi_hold().is_none()
            && self.b1_probe.is_none()
            && matches!((profile, depth), ("main", 8) | ("main10", 10))
            && (1..=51).contains(&qp)
            && rate.mode == "cqp"
            && rate.hevc_cqp == Some(qp)
            && (rate.average_kbps, rate.peak_kbps, rate.buffer_kbits) == (0, 0, 0)
    }

    /// Bind the requested control to this open. The caller must still parse
    /// the three length-prefixed samples and enforce QP throughout the job.
    fn cqp_probe(&self, api: &str, profile: &str, depth: u8, qp: u8) -> Option<[Vec<u8>; 3]> {
        if !self.matches_cqp(api, profile, depth, qp) {
            return None;
        }
        let decode = |s: &String| {
            if s.is_empty() || s.len() > 256 * 1024 {
                return None;
            }
            base64_decode(s).filter(|sample| !sample.is_empty())
        };
        let [first, predicted, forced] = self.cqp_probe.as_ref()?;
        Some([decode(first)?, decode(predicted)?, decode(forced)?])
    }

    pub fn confirmed_request(&self, api: &str, profile: &str, depth: u8, average: u32) -> Option<&'static str> {
        // A held VAAPI movie must be selected explicitly with its exact length.
        if self.vaapi_hold().is_some() {
            return None;
        }
        self.bitrate_request(api, profile, depth, average)
    }

    fn bitrate_request(&self, api: &str, profile: &str, depth: u8, average: u32) -> Option<&'static str> {
        let rate = &self.requested_rate;
        if !self.matches_session(api, profile, depth)
            || rate.average_kbps != average
            || average == 0
            || rate.buffer_kbits != rate.peak_kbps
            || rate.hevc_cqp.is_some()
            || self.cqp_probe.is_some()
        {
            return None;
        }
        match rate.mode.as_str() {
            "vbr" if rate.peak_kbps == average.checked_mul(2)? => Some("VBR"),
            "cbr" if rate.peak_kbps == average => Some("CBR"),
            _ => None,
        }
    }
}

pub struct Opened {
    pub bridge: Option<BridgeReceipt>,
    pub job: u64,
    /// This job accepts NV12 (8-bit) or P010LE (Main10) in addition to planar pictures.
    pub surface: bool,
    /// The `avcC` (H.264) or `hvcC` (HEVC) record for the MP4 sample entry.
    pub codec_config: Vec<u8>,
    /// Frames the encoder can hold back.
    pub delay: u32,
    /// How many frames early a packet's `dts` is.
    pub reorder: u32,
    /// The helper's encoder API says this job runs on hardware.
    pub hardware: bool,
    /// The exact VT point confirmed by this session, absent in bitrate mode.
    pub vt_quality_permille: Option<u16>,
}

/// One MP4 sample: length-prefixed NAL units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

struct Incoming {
    reply: VideoReply,
    picture_claim: bool,
    // Only opened and flushed can have a rate receipt. Never retain frame JSON.
    receipt: String,
}

enum Line {
    Reply(Result<Incoming, String>),
    Closed,
}

type Reap = Box<dyn FnOnce() + Send>;

struct Permits {
    engine: Option<Arc<fleet::BridgePermit>>,
    // Independent of the device reservation, which may change after hello.
    _session: Option<fleet::SessionSlot>,
    reservation: Option<Arc<dyn Send + Sync>>,
}

struct Conn {
    child: Child,
    fallback: Sender<Reap>,
    permits: Permits,
    /// Request lines for the writer thread, which owns the helper's stdin: a helper that stops
    /// reading can block that thread, never the export waiting for it.
    input: Sender<Vec<u8>>,
    written: Receiver<Result<(), String>>,
    rx: Receiver<Line>,
}

struct Shared {
    exchange: Exchange,
    file: File,
}

fn write_at(file: &mut File, at: u64, bytes: &[u8]) -> Result<(), VideoError> {
    file.seek(SeekFrom::Start(at)).and_then(|_| file.write_all(bytes)).map_err(|e| VideoError::Request(format!("frame exchange: {e}")))
}

struct JobState {
    sparse: Vec<sparse::Slot>,
    /// Slot proving the contents of the VT session's retained picture.
    /// The helper owns that picture independently of the exchange slot.
    retained_slot: Option<usize>,
    pipe_surface: Option<retained::Surface>,
    proven_repeats: u64,
    elided_bytes: u128,
    pressure: Option<pressure::Observed>,
    picture: PictureLayout,
    surface: bool,
    repeat_surface: bool,
    surface_patch: bool,
    previous_surface: Option<u64>,
    planar_repeat: bool,
    previous_planar: Option<u64>,
    slots: Vec<Slot>,
    flush: Region,
    sent: VecDeque<Instant>,
    packets: VecDeque<EncodedPacket>,
    delay: u64,
    /// Frames answered whose packets have not come.
    held: u64,
    /// Successful input writes only, excluding slot waits, response reads,
    /// packet writes, exchange reservation and helper-side work.
    input_bytes: u128,
    input_write_time: Duration,
    surface_time: Option<surface_time::SurfaceTime>,
}

pub struct VideoHelper<'a> {
    conn: Option<Conn>,
    adapter: Option<isolation::Adapter>,
    active_device: Option<String>,
    reject_picture_claims: bool,
    calibration: Option<Arc<InstalledCalibration>>,
    pair_frames: Option<u64>,
    pair_key: Option<u64>,
    shared: Option<Shared>,
    jobs: Jobs,
    state: HashMap<u64, JobState>,
    // Keep the proof across a pre-dispatch refusal that closes the job.
    undispatched: Option<u64>,
    dedicated_export: Option<u64>,
    vt: Option<vt::Trial>,
    vt_settings: Option<vt::Settings>,
    vt_depth: vt_layout::Depth,
    last_pressure: Option<(u64, String)>,
    bridge: Option<BridgeReceipt>,
    nvenc_trial: Option<std::ffi::OsString>,
    bridge_rate: Option<std::ffi::OsString>,
    bridge_mode: Option<String>,
    intel_tune: Option<String>,
    bridge_reorder: Option<u32>,
    vt_sparse_input: bool,
    nvenc_tail: Option<String>,
    devices: Vec<Device>,
    version: String,
    opts: Options,
    stop: Option<&'a AtomicBool>,
    /// When `hello` and the first `encode.open` must be answered.
    start_by: Option<Instant>,
}

/// Job ids are never reused within one helper process. A new helper starts from the highest id
/// opened so far, which keeps them apart in the log but is not a promise across processes.
static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl VideoHelper<'static> {
    pub fn start(program: &Path) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        cmd.arg(HELPER_ARG);
        VideoHelper::start_with(cmd, Options::default())
    }

    /// For a prepared command (tests give the stand-in helper its settings in the environment).
    pub fn start_with(cmd: Command, opts: Options) -> Result<Self, String> {
        VideoHelper::launch(cmd, opts, None, None, None, None).map_err(|e| e.to_string())
    }
}

impl<'a> VideoHelper<'a> {
    /// For an export the user can `stop` at any time, also while the helper hangs. The helper has
    /// `start_timeout` in all to say hello and open the first job.
    pub fn start_for_export(cmd: Command, opts: Options, start_timeout: Duration, stop: Option<&'a AtomicBool>) -> Result<Self, VideoError> {
        VideoHelper::launch(cmd, opts, Some(deadline(start_timeout)), stop, None, None)
    }

    /// Start one explicitly named adapter. Never persist a local program path in the block list.
    /// Legacy launches share crash accounting. A bridge explicitly bound to an API
    /// by the caller must not disable the other APIs on the same executable.
    pub fn start_adapter(cmd: Command, opts: Options, start_by: Instant, stop: Option<&'a AtomicBool>) -> Result<Self, VideoError> {
        let adapter = isolation::Adapter::new(&cmd)?;
        Self::launch(cmd, opts, Some(start_by), stop, Some(adapter), None)
    }

    /// Keep the host's exclusive engine reservation through hello, open and
    /// asynchronous child teardown, including a cancelled startup.
    pub fn start_reserved(
        cmd: Command,
        opts: Options,
        start_by: Instant,
        stop: Option<&'a AtomicBool>,
        pinned: bool,
        reservation: Arc<dyn Send + Sync>,
    ) -> Result<Self, VideoError> {
        let adapter = pinned.then(|| isolation::Adapter::new(&cmd)).transpose()?;
        Self::launch(cmd, opts, Some(start_by), stop, adapter, Some(reservation))
    }

    /// An unpinned helper identifies its engine only after hello. Change
    /// reservations between attempts, never while an encode job is open.
    pub fn set_reservation(&mut self, reservation: Option<Arc<dyn Send + Sync>>) -> Result<(), VideoError> {
        if !self.state.is_empty() || self.jobs.cancelling() != 0 {
            return Err(VideoError::Request("cannot change an active engine reservation".into()));
        }
        self.alive()?;
        if let Some(conn) = &mut self.conn {
            conn.permits.reservation = reservation;
        }
        Ok(())
    }

    fn launch(
        mut cmd: Command,
        opts: Options,
        start_by: Option<Instant>,
        stop: Option<&'a AtomicBool>,
        adapter: Option<isolation::Adapter>,
        reservation: Option<Arc<dyn Send + Sync>>,
    ) -> Result<Self, VideoError> {
        let blocked = match &adapter {
            Some(adapter) => blocklist::video_blocked(adapter.launch_id()),
            None => blocklist::is_blocked(BLOCK_ID),
        };
        if blocked {
            return Err(VideoError::Helper("the video helper was turned off after it stopped 3 times; retry it in Settings".into()));
        }
        let session = if start_by.is_some() && std::env::var_os("EFFECTCRAFT_ENCODER_SESSION_POOL").is_some_and(|v| v == "1") {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                return Err(VideoError::Stopped);
            }
            Some(fleet::SessionSlot::acquire()?)
        } else {
            None
        };
        let failed = |what: &str, e: std::io::Error| VideoError::Request(format!("can't {what} the frame exchange file: {e}"));
        let exchange = Exchange::create().map_err(|e| failed("create", e))?;
        let file = OpenOptions::new().read(true).write(true).open(exchange.path()).map_err(|e| failed("open", e))?;
        if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(VideoError::Stopped);
        }
        if start_by.is_some_and(|by| Instant::now() >= by) {
            return Err(VideoError::Request("no time left to start the video helper".into()));
        }
        let nvenc_trial = isolation::setting(&cmd, "EFFECTCRAFT_NVENC_TRIAL");
        let bridge_rate = isolation::setting(&cmd, "EFFECTCRAFT_HW_RATE");
        let bridge_mode = cmd.get_args().find_map(|arg| arg.to_str()?.strip_prefix("--encode-mode=").map(str::to_owned));
        let intel_tune = cmd.get_args().find_map(|arg| arg.to_str()?.strip_prefix("--intel-tune=").map(str::to_owned));
        let bridge_reorder = isolation::bridge_reorder(&cmd);
        let vt_depth = vt_layout::Depth::from_command(&cmd);
        let vt_sparse_input = isolation::setting(&cmd, "EFFECTCRAFT_VT_SPARSE_INPUT").as_deref() == Some(std::ffi::OsStr::new("1"));
        let nvenc_tail = cmd.get_args().find_map(|arg| arg.to_str()?.strip_prefix("--nvenc-tail=").map(str::to_owned));
        cmd.env_remove("EFFECTCRAFT_HW_PAIR_V1").env_remove("EFFECTCRAFT_HW_PAIR_GENERATION");
        let permits = Permits { engine: None, reservation, _session: session };
        let conn = spawn(&mut cmd, permits).map_err(VideoError::Request)?;
        let first = NEXT_JOB.load(std::sync::atomic::Ordering::Relaxed);
        let shared = Some(Shared { exchange, file });
        let mut helper = VideoHelper {
            conn: Some(conn),
            adapter,
            active_device: None,
            reject_picture_claims: false,
            calibration: None,
            pair_frames: None,
            pair_key: None,
            shared,
            jobs: Jobs::new(first),
            state: HashMap::new(),
            undispatched: None,
            dedicated_export: None,
            vt: None,
            vt_settings: None,
            vt_depth,
            last_pressure: None,
            bridge: None,
            nvenc_trial,
            bridge_rate,
            bridge_mode,
            intel_tune,
            bridge_reorder,
            vt_sparse_input,
            nvenc_tail,
            devices: vec![],
            version: String::new(),
            opts,
            stop,
            start_by,
        };
        helper.hello()?;
        Ok(helper)
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    /// Only the host's explicit live bitrate probe routes opt into paired dispatch.
    pub fn set_pair_frames(&mut self, frames: u64) {
        self.pair_frames = Some(frames);
    }

    /// Require installation evidence for the exact device and wire plan before encode.open.
    pub fn require_calibration(&mut self, calibration: Arc<InstalledCalibration>) {
        self.calibration = Some(calibration);
    }

    /// Opaque settings generation for the operator's paired throughput trial.
    pub fn pair_key(&self) -> Option<u64> {
        self.pair_key
    }

    /// The helper program's own version.
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn is_running(&self) -> bool {
        self.conn.is_some()
    }

    fn hello(&mut self) -> Result<(), VideoError> {
        let frames = self.shared.as_ref().map(|s| s.exchange.path().to_string_lossy().into_owned()).unwrap_or_default();
        let hello = VideoRequest::Hello { version: PROTOCOL_VERSION, frames, video: VIDEO_VERSION };
        self.send(&hello, self.start_wait())?;
        let Incoming { reply, .. } = self.next(self.start_wait())?.ok_or_else(|| self.broke("the video helper did not say hello in time".into()))?;
        if let VideoReply::Hello { helper_version, .. } = &reply {
            self.version.clone_from(helper_version);
        }
        match check_hello(reply, env!("CARGO_PKG_VERSION")) {
            Ok(video) => self.devices = video.devices,
            Err(why) => {
                self.stop(false);
                return Err(VideoError::Helper(why));
            }
        }
        // Both sides have it open: nothing is left behind if either dies.
        if let Some(s) = self.shared.as_mut() {
            s.exchange.unlink();
        }
        Ok(())
    }

    /// Whether the active VT session returned live rate and timing properties
    /// matching this open. A launch-plan echo does not set this flag.
    pub fn vt_settings_confirmed(&self) -> bool {
        self.vt_settings.as_ref().is_some_and(vt::Settings::confirmed)
    }

    /// Start a job. One job at a time: a second open is refused until the first is finished or
    /// cancelled, so every job's error reaches its own caller. Settings the device can't do are
    /// refused here too, before anything is opened.
    pub fn open_encoder(&mut self, p: &EncodeParams) -> Result<Opened, VideoError> {
        self.open_with_limits(p, MAX_FRAMES_IN_FLIGHT, u64::MAX, None, None)
    }

    /// For helpers that acknowledge copied inputs promptly, even when buffering output.
    /// Use at most two slots and bound this job's exchange regions, including flush space.
    /// This does not shrink an exchange file grown by a previous job.
    pub fn open_encoder_bounded(&mut self, p: &EncodeParams, max_exchange_bytes: u64) -> Result<Opened, VideoError> {
        self.open_with_limits(p, 2, max_exchange_bytes, None, None)
    }

    /// Require the exact probe, prepared properties and final sample totals for
    /// the same point passed to the executable with [`vt::Point::argument`].
    pub fn open_vt_encoder_bounded(&mut self, point: &vt::Point, max_exchange_bytes: u64) -> Result<Opened, VideoError> {
        let params = point.params(&self.devices).map_err(|why| VideoError::Job { code: ErrorCode::Unsupported, message: why.into() })?;
        self.open_with_limits(&params, 2, max_exchange_bytes, Some(vt::Trial::new(point)), None)
    }

    /// Require the capped quality capability and a live differential probe.
    pub fn open_nvenc_cq(&mut self, p: &EncodeParams, target: NvencCq, max_exchange_bytes: u64) -> Result<Opened, VideoError> {
        self.open_with_limits(p, 2, max_exchange_bytes, None, Some(HevcRate::Target(target)))
    }

    /// Refuse the session before returning a usable job unless the bridge
    /// receipt matches and the caller verifies the coded samples against hvcC.
    pub fn open_cqp_encoder_bounded(
        &mut self,
        p: &EncodeParams,
        qp: u8,
        max_exchange_bytes: u64,
        verify: impl FnOnce(&[u8], &[Vec<u8>; 3]) -> bool,
    ) -> Result<Opened, VideoError> {
        let mut opened = self.open_with_limits(p, 2, max_exchange_bytes, None, Some(HevcRate::Fixed(qp)))?;
        let probe = opened.bridge.as_ref().and_then(|receipt| {
            let device = self.devices.iter().find(|device| device.id == p.device)?;
            let depth = if p.profile == "main10" { 10 } else { 8 };
            // Slice QP cannot identify the cadence, GOP or launch preset.
            // Bind named adapters to the live open before trusting the samples.
            if self.adapter.is_some() && (self.bridge_rate.is_some() || !opened.matches_cqp_launch(&device.api, p, depth, self.bridge_mode.as_deref(), qp)) {
                return None;
            }
            receipt.cqp_probe(&device.api, &p.profile, depth, qp)
        });
        if !opened.hardware || opened.reorder != 0 || !probe.is_some_and(|samples| verify(&opened.codec_config, &samples)) {
            // A valid stream with adaptive QP is unsupported here. Do not
            // count a policy refusal as a helper crash.
            self.stop(false);
            return Err(VideoError::Job { code: ErrorCode::Unsupported, message: "unverified HEVC fixed-QP session".into() });
        }
        // Release the encoded samples after validation. The receipt must
        // survive so the host can distinguish a bridge from driver readback.
        if let Some(receipt) = &mut opened.bridge {
            receipt.cqp_probe = None;
        }
        Ok(opened)
    }

    fn open_with_limits(
        &mut self,
        p: &EncodeParams,
        max_slots: usize,
        max_exchange_bytes: u64,
        vt: Option<vt::Trial>,
        hevc: Option<HevcRate>,
    ) -> Result<Opened, VideoError> {
        self.alive()?;
        if !self.state.is_empty() {
            return Err(VideoError::Request("a video job is already open on this helper: finish or cancel it first".into()));
        }
        // The two strings alone cannot fit, even before JSON escaping.
        // Reject them before capability errors copy either into a diagnostic.
        if p.device.len().saturating_add(p.profile.len()) >= MAX_LINE {
            return Err(VideoError::Request("the video open does not fit a control line".into()));
        }
        let picture =
            PictureLayout::new(p.codec, &p.profile, p.width, p.height).map_err(|message| VideoError::Job { code: ErrorCode::Unsupported, message })?;
        let in_len = picture.len;
        if in_len > MAX_BYTES_IN_FLIGHT {
            let message = format!("a {}×{} picture is larger than {} MiB", p.width, p.height, MAX_BYTES_IN_FLIGHT >> 20);
            return Err(VideoError::Job { code: ErrorCode::Unsupported, message });
        }
        let (hevc_cqp, nvenc_cq) = match hevc {
            Some(HevcRate::Fixed(qp)) => (Some(qp), None),
            Some(HevcRate::Target(target)) => (None, Some(target)),
            None => (None, None),
        };
        self.check_stop()?;
        let (device, surface, repeat_surface) = self.negotiate_input(p, picture, hevc)?;
        let nvenc = device.api.eq_ignore_ascii_case("nvenc");
        let mf = device.api.eq_ignore_ascii_case("mf");
        let videotoolbox = device.api.eq_ignore_ascii_case("VideoToolbox");
        let mut out_len = (in_len / 4).max(1 << 20);
        let mut count = (MAX_BYTES_IN_FLIGHT / in_len).clamp(1, max_slots as u64);
        if videotoolbox && max_slots == 2 {
            if let Some(limit) = vt.as_ref().and_then(vt::Trial::packet_limit) {
                out_len = out_len.min(limit);
            }
            if count == 2 && !self.vt_depth.fits_pair(in_len, out_len, max_exchange_bytes) {
                count = 1;
            }
        }
        let (slots, end) = layout(0, in_len, out_len, count);
        let build = |job| EncodeOpen {
            job,
            device: p.device.clone(),
            codec: p.codec,
            width: p.width,
            height: p.height,
            rate: p.rate,
            bitrate_kbps: p.bitrate_kbps,
            hevc_cqp,
            nvenc_cq,
            vt_quality_permille: p.vt_quality_permille,
            profile: p.profile.clone(),
            bit_depth: picture.bit_depth,
            keyint: p.keyint,
            colour: p.colour,
            slots: slots.clone(),
        };
        // A request that can't be written is found before the job, the ids and the regions exist.
        request_line(&VideoRequest::EncodeOpen(build(self.jobs.next_id()))).map_err(VideoError::Request)?;
        let process_bridge = self.adapter.is_some()
            && device.api.eq_ignore_ascii_case(&p.device)
            && matches!(p.device.as_str(), "nvenc" | "qsv" | "vaapi" | "amf" | "mf" | "d3d12va");
        let patch_api = device.api.eq_ignore_ascii_case("amf") || device.api.eq_ignore_ascii_case("qsv");
        let reject_picture_claims = nvenc || patch_api || device.api.eq_ignore_ascii_case("vaapi") || device.api.eq_ignore_ascii_case("d3d12va");
        let known_pipe = reject_picture_claims && device.api.eq_ignore_ascii_case(&p.device);
        let probe = self.adapter.as_ref().map(|a| a.check(&self.version, device, &build(0), self.start_wait())).transpose()?;
        let over_budget =
            || VideoError::Job { code: ErrorCode::Unsupported, message: format!("the video job needs more than {max_exchange_bytes} bytes of exchange space") };
        if end > max_exchange_bytes {
            return Err(over_budget());
        }
        // The process bridge runs its hardware probe on encode.open.
        // Reserve before allocating the exchange or sending the request.
        let paired_vt = videotoolbox && vt.is_some();
        let generation = self.calibration.as_ref().map(|c| c.generation.as_str());
        let key = self.pair_frames.and_then(|frames| probe.as_ref()?.pair_key(frames, generation));
        if let Some(c) = &self.calibration {
            let movie = CalibrationWorkload {
                codec: p.codec,
                bit_depth: picture.bit_depth,
                width: p.width,
                height: p.height,
                frames: self.pair_frames.ok_or(VideoError::Uncalibrated)?,
                kbps: p.bitrate_kbps,
            };
            if !device.api.eq_ignore_ascii_case(&c.api) || !key.is_some_and(|k| c.accepts_movie(k, movie)) {
                return Err(VideoError::Uncalibrated);
            }
        }
        let gated = process_bridge || (paired_vt && std::env::var_os("EFFECTCRAFT_HW_PAIR_V1").is_some());
        let engine = gated.then(|| fleet::BridgePermit::acquire(key, &device.api, probe.as_ref().and_then(|p| p.physical))).transpose()?;
        self.pair_key = key;
        self.grow(end)?;
        let msg = self.jobs.open(build).map_err(|e| VideoError::Request(e.to_string()))?;
        if let Some(conn) = &mut self.conn {
            conn.permits.engine = engine;
        }
        let plan = probe.as_ref().and_then(|probe| probe.plan);
        self.active_device = probe.map(|probe| probe.block_id);
        self.reject_picture_claims = reject_picture_claims;
        self.vt_settings = videotoolbox.then(|| vt::Settings::new(p, vt.as_ref()));
        self.vt = vt;
        self.last_pressure = None;
        self.bridge = None;
        let job = msg.job;
        NEXT_JOB.fetch_max(self.jobs.next_id(), std::sync::atomic::Ordering::Relaxed);
        self.send(&VideoRequest::EncodeOpen(msg), self.start_wait())?;
        let waiting = Instant::now();
        let (config, delay, reorder, hardware, vt_quality_permille) = loop {
            match self.receive(self.start_wait())? {
                Some(Verdict::Opened { job: j, codec_config, delay, reorder, hardware, vt_quality_permille }) if j == job => {
                    break (codec_config, delay, reorder, hardware, vt_quality_permille);
                }
                Some(other) => self.open_reply_error(job, other, plan)?,
                None => return Err(self.open_timeout(plan, waiting)),
            }
        };
        let Some(codec_config) = base64_decode(&config) else {
            return Err(self.broke("the video helper sent a codec_config that is not base64".into()));
        };
        let opened = Opened { job, surface, codec_config, delay, reorder, hardware, vt_quality_permille, bridge: self.bridge.take() };
        if !opened.matches_intel_trial(self.intel_tune.as_deref(), process_bridge, p, picture.bit_depth) {
            if opened.reported_live_probe() {
                return Err(self.broke("live probe contradicts the requested Intel trial".into()));
            }
            // Older helpers may not support the trial. Decline before input
            // without treating missing evidence as a device crash.
            self.check_stop()?;
            self.stop(false);
            return Err(VideoError::Job { code: ErrorCode::Unsupported, message: "missing or inconsistent Intel trial evidence".into() });
        }
        let requested = if nvenc { self.nvenc_trial.as_deref() } else { None };
        if !opened.matches_nvenc_trial(requested, p, picture.bit_depth)
            || !opened.matches_nvenc_cq(nvenc_cq, p, picture.bit_depth)
            || !opened.matches_nvenc_tail(self.nvenc_tail.as_deref(), p, picture.bit_depth)
        {
            // A legacy bridge can ignore the setting or lack the new
            // contrast evidence. Refuse the job without blocking the device.
            self.stop(false);
            return Err(VideoError::Job { code: ErrorCode::Unsupported, message: "missing or inconsistent NVENC trial evidence".into() });
        }
        if (mf || process_bridge)
            && p.bitrate_kbps > 0
            && opened.bridge.is_some()
            && !opened.matches_bridge_rate(self.bridge_rate.as_deref(), p, picture.bit_depth)
        {
            return Err(self.broke("the bridge reported a different bitrate request".into()));
        }
        if process_bridge
            && opened.bridge.is_some()
            && (self.bridge_reorder != Some(reorder)
                || (reorder != 0 && (p.keyint < 3 || p.bitrate_kbps == 0 || self.bridge_rate.as_deref().is_some_and(|mode| mode != "vbr"))))
        {
            return Err(self.broke("the bridge reported incompatible frame reordering".into()));
        }
        // Only the opened reply tells us how many outputs the encoder can hold.
        // Reserve the exact region finish will use before accepting the first input.
        let len = out_len.saturating_mul(u64::from(delay) + 1);
        // layout() inserts padding only at 64-byte boundaries. Refuse any
        // gaps, even if another bridge claims that they are safe to write.
        let reuse = process_bridge
            && count == 2
            && in_len.is_multiple_of(64)
            && out_len.is_multiple_of(64)
            && opened.flush_reuse_bytes(p, picture.bit_depth) == Some(len);
        let flush = Region { offset: if reuse { 0 } else { end }, len };
        let reserved = match flush.end().map(|size| size.max(end)).filter(|size| *size <= max_exchange_bytes) {
            Some(size) => self.grow(size),
            None => Err(over_budget()),
        };
        if let Err(e) = reserved {
            // (an export opens one job and has no time left to wait: its helper just ends)
            if self.start_by.is_some() {
                self.stop(false);
            } else {
                let _ = self.cancel(job);
            }
            return Err(e);
        }
        if videotoolbox {
            log::debug!(
                target: "effectcraft_helper_host",
                "VT exchange job {job}: {count} slots, {in_len} input and {out_len} output bytes each, delay {delay}, {} drain bytes",
                flush.len
            );
        }
        self.start_by = None;
        let amf_qsv = opened.bridge.as_ref().filter(|b| hardware && patch_api && b.provider.eq_ignore_ascii_case(&p.device));
        // Only the known raw pipes retain inputs in request order. The
        // opened receipt must explicitly rule out per-picture controls.
        let pipe_repeat = hardware
            && known_pipe
            && surface
            && repeat_surface
            && opened.bridge.as_ref().is_some_and(|bridge| {
                bridge.matches_session(&p.device, &p.profile, picture.bit_depth)
                    && bridge.picture_capabilities_v1.as_ref().is_some_and(|caps| caps.permits_repeat(bridge.planar_repeat_v1, bridge.surface_patch_v1))
            });
        let sparse = if self.vt_sparse_input && videotoolbox && hardware && surface && in_len >= 1 << 20 {
            slots.iter().map(|_| sparse::Slot::default()).collect()
        } else {
            Vec::new()
        };
        self.state.insert(
            job,
            JobState {
                sparse,
                retained_slot: None,
                pipe_surface: pipe_repeat.then(retained::Surface::default),
                proven_repeats: 0,
                elided_bytes: 0,
                pressure: if amf_qsv.is_some_and(|b| b.requested_mode.is_some()) {
                    Some(pressure::Observed::amf_qsv())
                } else {
                    (videotoolbox && hardware && reorder == 0).then(pressure::Observed::default)
                },
                picture,
                surface,
                repeat_surface,
                surface_patch: repeat_surface && amf_qsv.is_some_and(|b| b.surface_patch_v1),
                previous_surface: None,
                planar_repeat: repeat_surface && amf_qsv.is_some_and(|b| b.planar_repeat_v1),
                previous_planar: None,
                slots,
                flush,
                sent: VecDeque::new(),
                packets: VecDeque::new(),
                delay: u64::from(delay),
                held: 0,
                input_bytes: 0,
                input_write_time: Duration::ZERO,
                surface_time: (hardware && surface).then(surface_time::SurfaceTime::default),
            },
        );
        self.undispatched = Some(job);
        Ok(opened)
    }

    /// The owner will drop this process at the end of this one export.
    /// A terminal input or flush error therefore needs no exchange reuse handshake.
    pub fn dedicate_to_export(&mut self, job: u64) {
        self.dedicated_export = Some(job);
    }

    /// After a failed submit, the caller can discard this session and restart
    /// only if no input request could have reached the helper. A failed pipe
    /// write is ambiguous, even if no acknowledgement or packet arrived.
    pub fn no_input_dispatched(&self, job: u64) -> bool {
        self.undispatched == Some(job)
    }

    /// Send one picture. Waits for a reply when the slot or byte limit is reached.
    pub fn submit(&mut self, job: u64, picture: &Picture) -> Result<(), VideoError> {
        self.submit_input(job, Input::Eight([picture.y, picture.u, picture.v]))
    }

    /// Send tightly packed 4:2:0 planes of low-aligned 10-bit codes for an HEVC Main10 job.
    pub fn submit10(&mut self, job: u64, y: &[u16], u: &[u16], v: &[u16]) -> Result<(), VideoError> {
        self.submit_input(job, Input::Ten([y, u, v]))
    }

    /// When [`Opened::surface`] is true, send tight Y then interleaved UV, with no row padding.
    /// 8-bit jobs take NV12. Main10 takes P010LE with each code in the high ten bits.
    /// Planar and surface pictures share a frame sequence and may alternate in one job.
    pub fn submit_surface(&mut self, job: u64, bytes: &[u8]) -> Result<(), VideoError> {
        self.submit_input(job, Input::Surface(bytes))
    }

    /// Retention is negotiated independently of surface upload support.
    /// A new job has no previous surface yet, even when repeats are available.
    pub fn supports_surface_repeat(&self, job: u64) -> bool {
        self.state.get(&job).is_some_and(|state| state.repeat_surface)
    }

    pub fn supports_surface_patch(&self, job: u64) -> bool {
        self.state.get(&job).is_some_and(|state| state.surface_patch)
    }

    pub fn supports_planar_repeat(&self, job: u64) -> bool {
        self.state.get(&job).is_some_and(|state| state.planar_repeat)
    }

    /// Repeat a fully packed planar input only when the provider retained
    /// it. A planar reference can never authorize a surface patch.
    pub fn repeat_planar(&mut self, job: u64, previous: u64) -> Result<bool, VideoError> {
        self.alive()?;
        if self.drain(job)?.previous_planar != Some(previous) {
            return Ok(false);
        }
        self.submit_input(job, Input::Repeat(previous))?;
        Ok(true)
    }

    /// The caller retains the exact immutable input submitted at `previous`.
    /// Some returns actual slot bytes written, including zero for a repeat.
    /// None consumes nothing. A write or dispatch error is terminal.
    pub fn submit_surface_changes(&mut self, job: u64, previous: u64, prior: &[u8], bytes: &[u8]) -> Result<Option<u64>, VideoError> {
        // submit_input drains replies and rechecks the same generation.
        self.alive()?;
        let state = self.state.get(&job).ok_or_else(|| VideoError::Request("no such video job".into()))?;
        if !state.surface_patch || state.previous_surface != Some(previous) || bytes.len() as u64 != state.picture.len {
            return Ok(None);
        }
        let Some(changes) = patch::compare(prior, bytes) else { return Ok(None) };
        let written = changes.bytes;
        if changes.spans.is_empty() {
            self.submit_input(job, Input::Repeat(previous))?;
        } else {
            self.submit_input(job, Input::Patch { previous, bytes, changes })?;
        }
        Ok(Some(written))
    }

    /// Submit another display tick for the last surface. False means the caller
    /// must upload the picture normally. A dispatched request is never retried.
    pub fn repeat_surface(&mut self, job: u64) -> Result<bool, VideoError> {
        self.alive()?;
        let Some(previous) = self.drain(job)?.previous_surface else { return Ok(false) };
        self.submit_input(job, Input::Repeat(previous))?;
        Ok(true)
    }

    fn submit_input(&mut self, job: u64, input: Input<'_>) -> Result<(), VideoError> {
        self.alive()?;
        input.validate(self.drain(job)?)?;
        let (frame, slot) = loop {
            match self.jobs.start_frame(job) {
                Ok(x) => break x,
                Err(SendError::Full) => {
                    let start = Instant::now();
                    self.wait_for_reply(job)?;
                    if let Some(observed) = self.state.get_mut(&job).and_then(|st| st.pressure.as_mut()) {
                        observed.slot_wait(start.elapsed());
                    }
                }
                Err(e) => return Err(VideoError::Request(e.to_string())),
            }
        };
        // V1 has job-level keyint and no per-frame controls. Substitute
        // only the bare surface payload. Every frame still gets its own
        // request, ordinal, output slot, acknowledgement and packet checks.
        // VT needs an acknowledged IOSurface. The raw pipe also accepts
        // ordered dependencies while its previous write is outstanding.
        let start = Instant::now();
        let surface_work = matches!(input, Input::Surface(_) | Input::Patch { .. });
        let mut proven = false;
        let input = match input {
            Input::Surface(bytes) => {
                if let Some(st) = self.state.get(&job)
                    && let Some(previous) = st.previous_surface
                    && previous.checked_add(1) == Some(frame)
                    && (st.pipe_surface.as_ref().is_some_and(|cache| cache.proves(bytes))
                        || (st.sent.is_empty() && st.retained_slot.and_then(|i| st.sparse.get(i)).is_some_and(|cache| cache.proves(bytes))))
                {
                    proven = true;
                    Input::Repeat(previous)
                } else {
                    Input::Surface(bytes)
                }
            }
            other => other,
        };
        let surface = match &input {
            Input::Surface(bytes) => Some(*bytes),
            _ => None,
        };
        let planar = matches!(input, Input::Eight(_) | Input::Ten(_));
        let upload = !matches!(input, Input::Repeat(_));
        let dependent = matches!(input, Input::Repeat(_) | Input::Patch { .. });
        let sent = self.write_picture(job, frame, slot, input).and_then(|(request, written)| {
            let elapsed = start.elapsed();
            self.undispatched = None;
            self.send(&request, self.opts.frame_timeout).map(|()| (written, elapsed))
        });
        if matches!(sent, Err(VideoError::Request(_))) {
            // A local failure precedes dispatch. A pipe failure stops the helper instead.
            self.jobs.abandon_frame(job);
        }
        let (written, mut elapsed) = sent?;
        if let Some(st) = self.state.get_mut(&job) {
            let dispatched = Instant::now();
            if upload && let Some(cache) = &mut st.pipe_surface {
                cache.replace(surface);
                elapsed = elapsed.saturating_add(dispatched.elapsed());
            }
            if upload || proven {
                st.input_write_time = st.input_write_time.saturating_add(elapsed);
                if upload {
                    st.input_bytes += u128::from(written);
                    st.elided_bytes += u128::from(st.picture.len - written);
                }
            }
            if let Some(timer) = &mut st.surface_time {
                timer.record(start, surface_work, written, elapsed);
            }
            if surface.is_some() && st.repeat_surface && !st.sparse.is_empty() {
                st.retained_slot = Some(slot as usize);
            }
            if proven {
                st.proven_repeats += 1;
            }
            if let Some(observed) = &mut st.pressure {
                if dependent {
                    observed.dependent_input();
                } else {
                    observed.fresh_input(planar);
                }
            }
            let from_planes = planar || (!upload && st.previous_planar.is_some());
            st.previous_surface = (!from_planes && st.repeat_surface).then_some(frame);
            st.previous_planar = (from_planes && st.planar_repeat).then_some(frame);
            st.sent.push_back(dispatched);
        }
        Ok(())
    }

    pub fn take_packets(&mut self, job: u64) -> Result<Vec<EncodedPacket>, VideoError> {
        self.alive()?;
        let st = self.drain(job)?;
        Ok(st.packets.drain(..).collect())
    }

    /// Helper-reported waits and host surface timing for this job's accepted flush reply.
    pub fn backpressure(&self, job: u64) -> Option<&str> {
        self.last_pressure.as_ref().filter(|(id, _)| *id == job).map(|(_, summary)| summary.as_str())
    }

    /// End the stream: waits for every frame, then returns all packets not taken yet, and closes
    /// the job.
    pub fn finish(&mut self, job: u64) -> Result<Vec<EncodedPacket>, VideoError> {
        self.alive()?;
        while self.state.get(&job).is_some_and(|st| !st.sent.is_empty()) {
            self.wait_for_reply(job)?;
        }
        // apply() has copied every frame reply out of the slots. start_flush
        // independently refuses outstanding frames before lending them back.
        let out = self.state.get(&job).ok_or_else(|| VideoError::Request("no such video job".into()))?.flush;
        self.jobs.start_flush(job, out).map_err(|e| VideoError::Request(e.to_string()))?;
        self.send(&VideoRequest::EncodeFlush { job, out }, self.opts.load_timeout)?;
        // The batch and `encode.flushed` share one timeout.
        let end = deadline(self.opts.load_timeout);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.broke("the video helper did not finish the flush in time".into()));
            }
            match self.receive(left)? {
                Some(Verdict::Flushed { job: j }) if j == job => break,
                Some(Verdict::Packets { job: j, frame: None, .. }) if j == job => {}
                Some(other) => self.unexpected(job, other)?,
                None => return Err(self.broke("the video helper did not finish the flush in time".into())),
            }
        }
        let packets = self.state.get_mut(&job).map(|st| st.packets.drain(..).collect()).unwrap_or_default();
        self.close(job)?;
        Ok(packets)
    }

    /// Stop the job now. The helper has `frame_timeout` to answer `cancelled`, or it is stopped.
    pub fn cancel(&mut self, job: u64) -> Result<(), VideoError> {
        self.alive()?;
        self.jobs.cancel(job).map_err(|e| VideoError::Request(e.to_string()))?;
        self.cancel_sent(job)
    }

    /// Stop the helper because what it encoded is not usable. Counts towards the 3 stops.
    pub fn reject(&mut self, why: &str) {
        log::warn!("video helper: stopped: {why}");
        self.stop(true);
    }

    /// Only after `encode.flushed` or `cancelled`: until then the helper may still use the regions.
    fn close(&mut self, job: u64) -> Result<(), VideoError> {
        self.alive()?;
        self.jobs.close(job).map_err(|e| VideoError::Request(e.to_string()))?;
        self.send(&VideoRequest::EncodeClose { job }, self.control_wait())?;
        if let Some(st) = self.state.remove(&job) {
            log::debug!(
                target: "effectcraft_helper_host",
                "video exchange job {job} input {} bytes written in {} ns, {} logical read+write bytes on sender (excluding comparisons), {} flat bytes reused",
                st.input_bytes,
                st.input_write_time.as_nanos(),
                2 * st.input_bytes,
                st.elided_bytes
            );
        }
        self.vt = None;
        self.vt_settings = None;
        self.active_device = None;
        if let Some(conn) = &mut self.conn {
            conn.permits.engine = None;
        }
        Ok(())
    }

    fn alive(&self) -> Result<(), VideoError> {
        if self.conn.is_some() { Ok(()) } else { Err(VideoError::Helper("the video helper has stopped".into())) }
    }

    /// Reject unsupported jobs, otherwise report whether this job also accepts surfaces.
    fn negotiate_input(&self, p: &EncodeParams, picture: PictureLayout, hevc: Option<HevcRate>) -> Result<(&Device, bool, bool), VideoError> {
        let depth = picture.bit_depth;
        let refuse = |why: String| Err(VideoError::Job { code: ErrorCode::Unsupported, message: why });
        let codec = match p.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        };
        let Some(device) = self.devices.iter().find(|d| d.id == p.device) else {
            return refuse(format!("the video helper has no device {}", p.device));
        };
        if p.rate.contains(&0) || p.keyint == 0 {
            return refuse("the frame rate and keyframe interval must be positive".into());
        }
        let control = match (p.vt_quality_permille, p.bitrate_kbps, hevc) {
            (None, 1.., None) => "bitrate",
            (Some(1..=1000), 0, None) => "vt_quality_permille",
            (None, 0, Some(HevcRate::Fixed(1..=51))) if p.codec == Codec::Hevc && p.keyint >= 2 => "hevc_cqp",
            (None, 0, Some(HevcRate::Target(NvencCq { quality: 1..=51, peak_kbps: 1..=1_250_000 })))
                if p.codec == Codec::Hevc && p.keyint >= 2 && device.api.eq_ignore_ascii_case("nvenc") && self.nvenc_trial.is_none() =>
            {
                "nvenc_cq"
            }
            _ => return refuse("choose one supported bitrate, VT quality, HEVC fixed QP or NVENC target quality setting".into()),
        };
        if p.colour.range != ColourRange::Limited {
            return refuse("the video helper requires limited range".into());
        }
        // A device can advertise several configurations for a codec. Never combine
        // the size of one with the profile, depth or rate control of another.
        let mut matching = device
            .encode
            .iter()
            .filter(|caps| {
                caps.codec == codec
                    && (caps.min_size[0]..=caps.max_size[0]).contains(&p.width)
                    && (caps.min_size[1]..=caps.max_size[1]).contains(&p.height)
                    && caps.profiles.contains(&p.profile)
                    && caps.bit_depths.contains(&u32::from(depth))
                    && caps.rate_control.iter().any(|mode| mode == control)
            })
            .peekable();
        if matching.peek().is_none() {
            return refuse(format!(
                "{} can't encode {depth}-bit {codec} profile {} at {}×{} with {control} control",
                device.name, p.profile, p.width, p.height
            ));
        }
        let layout = picture.surface_layout().name();
        let colour = p.colour;
        let mut surface = false;
        if (colour.primaries, colour.transfer, colour.matrix) == (1, 1, 1) {
            for caps in matching.filter(|caps| caps.surface_formats.iter().any(|format| format == layout)) {
                surface = true;
                if caps.repeat_surface {
                    return Ok((device, true, true));
                }
            }
        }
        Ok((device, surface, false))
    }

    fn wait_for_reply(&mut self, job: u64) -> Result<(), VideoError> {
        let left = self.oldest_wait();
        loop {
            match self.receive(left)? {
                Some(Verdict::Packets { frame: Some(_), .. }) => return Ok(()),
                Some(other) => self.unexpected(job, other)?,
                None => return Err(self.broke(format!("the video helper did not answer a frame within {} s", self.opts.frame_timeout.as_secs_f64()))),
            }
        }
    }

    fn drain(&mut self, job: u64) -> Result<&mut JobState, VideoError> {
        // A stale id must not drain a refusal intended for the current job.
        if !self.state.contains_key(&job) {
            return Err(VideoError::Request("no such video job".into()));
        }
        while let Some(v) = self.receive(Duration::ZERO)? {
            self.unexpected(job, v)?;
        }
        self.state.get_mut(&job).ok_or_else(|| VideoError::Request("no such video job".into()))
    }

    fn open_timeout(&mut self, plan: Option<blocklist::ProbeTicket>, waiting: Instant) -> VideoError {
        // Only named adapters get probe tickets. Exclude setup, request
        // writes, scheduler overshoot and cleanup from the recorded wait.
        let waited = self.start_by.map(|by| by.min(Instant::now()).saturating_duration_since(waiting));
        let error = self.broke("the video helper did not answer encode.open in time".into());
        if let (Some(plan), Some(waited), VideoError::Helper(_)) = (plan, waited, &error) {
            blocklist::note_timeout(plan, waited);
        }
        error
    }

    // Only cache an actual open refusal after cancel and close succeeded.
    // Local budget, resource and protocol failures must be retried live.
    fn open_reply_error(&mut self, job: u64, verdict: Verdict, plan: Option<blocklist::ProbeTicket>) -> Result<(), VideoError> {
        let result = self.unexpected(job, verdict);
        if let Some(plan) = plan
            && matches!(result, Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))
            && self.is_running()
        {
            blocklist::note_refusal(plan);
        }
        result
    }

    /// Retire the failed job. Other verdicts took effect on arrival.
    /// Return the job error only to its caller.
    fn unexpected(&mut self, job: u64, v: Verdict) -> Result<(), VideoError> {
        let Verdict::JobError { job: failed, frame, code, message } = v else { return Ok(()) };
        // A device reset can leave the helper unable to answer cancel.
        // Only retire a dedicated process after dispatch. Open refusals
        // still need a clean handshake before they can be cached.
        if failed == job && self.dedicated_export == Some(job) && self.state.len() == 1 && !self.no_input_dispatched(job) {
            self.stop(false);
            self.check_stop()?;
            let message = match frame {
                Some(index) => format!("input frame index {index}: {message}"),
                None => format!("encoder drain: {message}"),
            };
            return Err(VideoError::Job { code, message });
        }
        if self.jobs.cancel(failed).is_ok() {
            match self.cancel_sent(failed) {
                // (the first error says what went wrong, even when the helper then breaks down)
                Err(e) if failed != job || matches!(e, VideoError::Stopped) => return Err(e),
                _ => {}
            }
        }
        if failed == job { Err(VideoError::Job { code, message }) } else { Ok(()) }
    }

    fn cancel_sent(&mut self, job: u64) -> Result<(), VideoError> {
        self.send(&VideoRequest::Cancel { job }, self.control_wait())?;
        loop {
            match self.receive(self.control_wait())? {
                Some(Verdict::Cancelled { job: j }) if j == job => break,
                Some(_) => {}
                None => return Err(self.broke("the video helper did not answer cancel in time".into())),
            }
        }
        self.close(job)
    }

    // A refusal during startup must not buy another frame timeout for cancel and close.
    fn control_wait(&self) -> Duration {
        if self.start_by.is_some() { self.opts.frame_timeout.min(self.start_wait()) } else { self.opts.frame_timeout }
    }

    fn oldest_wait(&self) -> Duration {
        let oldest = self.state.values().filter_map(|st| st.sent.front()).min();
        match oldest {
            Some(sent) => self.opts.frame_timeout.saturating_sub(sent.elapsed()),
            None => self.opts.frame_timeout,
        }
    }

    /// The time left to start: the export's one deadline, else the load timeout.
    fn start_wait(&self) -> Duration {
        self.start_by.map_or(self.opts.load_timeout, |by| by.saturating_duration_since(Instant::now()))
    }

    /// Ends the helper when the user asked to stop.
    fn check_stop(&mut self) -> Result<(), VideoError> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            self.stop(false);
            return Err(VideoError::Stopped);
        }
        Ok(())
    }

    /// A zero `timeout` only looks at what is already queued. A longer one ends at its deadline
    /// even if replies keep arriving.
    fn receive(&mut self, timeout: Duration) -> Result<Option<Verdict>, VideoError> {
        let end = deadline(timeout);
        let mut dropped = 0;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let spent = if timeout.is_zero() { dropped >= MAX_DROPPED_PER_POLL } else { left.is_zero() };
            if spent {
                return Ok(None);
            }
            let Some(Incoming { reply, receipt, picture_claim }) = self.next(left)? else { return Ok(None) };
            match self.jobs.receive(&reply) {
                Verdict::Dropped => {
                    dropped += 1;
                    log::info!("video helper: dropped a late reply: {reply:?}");
                }
                Verdict::Break(why) => return Err(self.broke(why)),
                verdict => {
                    // Only live replies count. Reject before copying even a
                    // delayed packet out of its slot or accepting a drain.
                    if self.reject_picture_claims && picture_claim {
                        return Err(self.broke("unnegotiated ROI or picture QP claim from the video helper".into()));
                    }
                    self.apply(&verdict)?;
                    if matches!(&verdict, Verdict::Opened { .. } | Verdict::Flushed { .. }) {
                        let flush = matches!(&verdict, Verdict::Flushed { .. });
                        if let Err(why) = vt::Settings::observe(self.vt_settings.as_mut(), &receipt, flush) {
                            // A driver can legitimately refuse a property. Retire
                            // the session without counting this as a device crash.
                            self.check_stop()?;
                            self.stop(false);
                            let code = if flush { ErrorCode::Encoder } else { ErrorCode::Unsupported };
                            return Err(VideoError::Job { code, message: why.into() });
                        }
                    }
                    if matches!(&verdict, Verdict::Opened { .. }) && self.vt.is_none() {
                        // Opening is serialized. Only an accepted, matching job reaches here.
                        // Legacy v1 opens have no rate extension and may serve plain bitrate jobs.
                        self.bridge = match serde_json::from_str(&receipt) {
                            Ok(bridge) => Some(bridge),
                            Err(_) if probe::claims_bridge(&receipt) => return Err(self.broke("incomplete or invalid encoder probe receipt".into())),
                            Err(_) => None,
                        };
                    }
                    if let Some(trial) = &mut self.vt
                        && let Err(rejection) = trial.observe(&verdict, &receipt)
                    {
                        match rejection {
                            vt::Rejection::Protocol(why) => return Err(self.broke(why.into())),
                            vt::Rejection::Budget(why) => {
                                // A valid encode can miss a calibration. Retire
                                // queued work without charging a device crash.
                                let message = trial.budget_message(why);
                                self.check_stop()?;
                                self.stop(false);
                                return Err(VideoError::Job { code: ErrorCode::Encoder, message });
                            }
                        }
                    }
                    if let Verdict::Flushed { job } = &verdict
                        && let Some(st) = self.state.get(job)
                    {
                        let flush = Instant::now();
                        let mut summary = None;
                        if let Some(observed) = &st.pressure {
                            summary = match observed.summary(&receipt, st.delay, st.picture) {
                                Ok(summary) => summary,
                                Err(why) => return Err(self.broke(why.into())),
                            };
                        }
                        if let Some(text) = &mut summary
                            && !st.sparse.is_empty()
                        {
                            text.push_str(&format!(
                                ", host input {} B written, {} B reused in slots ({} ns), {} proven VT repeats",
                                st.input_bytes,
                                st.elided_bytes,
                                st.input_write_time.as_nanos(),
                                st.proven_repeats
                            ));
                        }
                        if let Some(host) = st.surface_time.as_ref().and_then(|timer| timer.summary(st.picture.surface_layout().name(), flush)) {
                            match &mut summary {
                                Some(text) => text.push_str(&format!(", {host}")),
                                None => summary = Some(host),
                            }
                        }
                        if let Some(text) = &mut summary
                            && st.pipe_surface.is_some()
                        {
                            text.push_str(&format!(", {} proven pipe repeats", st.proven_repeats));
                        }
                        self.last_pressure = summary.map(|text| (*job, text));
                    }
                    return Ok(Some(verdict));
                }
            }
        }
    }

    /// Packets are copied out of the exchange file as soon as they arrive: the slot they sit in
    /// is free for the next frame from this moment.
    fn apply(&mut self, v: &Verdict) -> Result<(), VideoError> {
        let Verdict::Packets { job, frame, packets, .. } = v else { return Ok(()) };
        let mut taken = Vec::with_capacity(packets.len());
        for p in packets {
            let data = match self.read_at(p.offset, p.len) {
                Ok(data) => data,
                Err(e) => {
                    // The frame is answered but its packets are lost: the job can't go on, and the
                    // fault is ours, not the helper's.
                    self.stop(false);
                    return Err(VideoError::Helper(e.to_string()));
                }
            };
            taken.push(EncodedPacket { data, pts: p.pts, dts: p.dts, key: p.key });
        }
        if let Some(st) = self.state.get_mut(job) {
            let due = st.held + u64::from(frame.is_some());
            let left = due.checked_sub(taken.len() as u64).filter(|n| *n <= if frame.is_some() { st.delay } else { 0 });
            let Some(left) = left else {
                let why = format!("the video helper returned {} packets where {due} were due and at most {} may wait", taken.len(), st.delay);
                return Err(self.broke(why));
            };
            st.held = left;
            if let Some(observed) = &mut st.pressure {
                observed.packets(*frame, left, taken.len() as u64);
            }
            st.packets.extend(taken);
            if frame.is_some() {
                st.sent.pop_front();
            }
        }
        Ok(())
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Incoming>, VideoError> {
        let end = deadline(timeout);
        let line = loop {
            self.check_stop()?;
            let Some(conn) = self.conn.as_ref() else { return Err(VideoError::Helper("the video helper has stopped".into())) };
            let left = end.saturating_duration_since(Instant::now());
            match conn.rx.recv_timeout(left.min(STOP_POLL)) {
                Err(RecvTimeoutError::Timeout) if left > STOP_POLL => {}
                other => break other,
            }
        };
        let Some(conn) = self.conn.as_mut() else { return Err(VideoError::Helper("the video helper has stopped".into())) };
        match line {
            Ok(Line::Reply(Ok(reply))) => Ok(Some(reply)),
            Ok(Line::Reply(Err(why))) => Err(self.broke(why)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Ok(Line::Closed) | Err(RecvTimeoutError::Disconnected) => {
                // EOF already failed the protocol. Do not spend the next
                // adapter's startup budget waiting for a nicer diagnostic.
                let status = match conn.child.try_wait() {
                    Ok(Some(s)) => s.to_string(),
                    _ => "closed its output".into(),
                };
                Err(self.broke(format!("the video helper stopped ({status})")))
            }
        }
    }

    fn send(&mut self, r: &VideoRequest, timeout: Duration) -> Result<(), VideoError> {
        let line = request_line(r).map_err(VideoError::Request)?;
        self.alive()?;
        let end = deadline(timeout);
        let mut line = Some(line.into_bytes());
        let written = loop {
            self.check_stop()?;
            let Some(conn) = self.conn.as_ref() else { return Err(VideoError::Helper("the video helper has stopped".into())) };
            if line.take().is_some_and(|line| conn.input.send(line).is_err()) {
                break Err("its input is closed".to_string());
            }
            let left = end.saturating_duration_since(Instant::now());
            match conn.written.recv_timeout(left.min(STOP_POLL)) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Timeout) if left > STOP_POLL => {}
                Err(RecvTimeoutError::Timeout) => break Err(format!("it did not take a request within {} s", timeout.as_secs())),
                Err(RecvTimeoutError::Disconnected) => break Err("its input is closed".into()),
            }
        };
        written.map_err(|why| self.broke(format!("can't write to the video helper: {why}")))
    }

    fn broke(&mut self, why: String) -> VideoError {
        // (what goes wrong once the user asked to stop is not the helper's fault)
        if let Err(stopped) = self.check_stop() {
            return stopped;
        }
        self.stop(true);
        VideoError::Helper(why)
    }

    /// Kill the helper, wait for it at most `stop_wait`, and drop the exchange file: whatever
    /// else still has it mapped can only write into a file nobody reads, and the next helper
    /// gets a new one.
    fn stop(&mut self, count: bool) {
        let Some(mut conn) = self.conn.take() else { return };
        self.shared = None;
        let _ = conn.child.kill();
        let started = Instant::now();
        let wait = self.start_by.map_or(self.opts.stop_wait, |by| self.opts.stop_wait.min(by.saturating_duration_since(started)));
        let stopped = poll_exit(|| !matches!(conn.child.try_wait(), Ok(Some(_))), || wait.saturating_sub(started.elapsed()), std::thread::sleep);
        if !stopped {
            // Dropping Child does not reap it. Keep a slow exit off the
            // export thread, including when the probe exhausted its budget.
            let mut child = conn.child;
            drop(conn.input);
            let task = reap_task(move || child.wait().map(|_| ()), conn.permits);
            dispatch_reap(task, conn.fallback, spawn_reaper);
        }
        if !count {
            return;
        }
        let blocked = match &self.adapter {
            Some(adapter) => blocklist::note_video_crash(self.active_device.as_deref().unwrap_or_else(|| adapter.launch_id())),
            None => blocklist::note_crash(BLOCK_ID),
        };
        if blocked {
            log::warn!("video helper: stopped {} times, turned off", blocklist::CRASH_LIMIT);
        }
    }

    fn grow(&mut self, len: u64) -> Result<(), VideoError> {
        let started = Instant::now();
        let failed = |e| VideoError::Request(format!("can't reserve {} MiB for the frame exchange: {e}", len.div_ceil(1 << 20)));
        let mut at = self.exchange_file()?.seek(SeekFrom::End(0)).map_err(failed)?;
        // Reserve real space before input. Check cancellation and the
        // provider's remaining startup time between chunks, including flush.
        let mut reservation = reservation::Growth::default();
        loop {
            self.check_stop()?;
            if self.start_by.is_some() && self.start_wait().is_zero() {
                return Err(VideoError::Request("could not reserve the frame exchange in time".into()));
            }
            if at >= len {
                reservation.report(started);
                return Ok(());
            }
            at += reservation.extend(self.exchange_file()?, at, len - at).map_err(failed)?;
        }
    }

    fn exchange_file(&mut self) -> Result<&mut File, VideoError> {
        self.shared.as_mut().map(|s| &mut s.file).ok_or_else(|| VideoError::Helper("the video helper has stopped".into()))
    }

    fn write_picture(&mut self, job: u64, frame: u64, slot: u32, input: Input<'_>) -> Result<(VideoRequest, u64), VideoError> {
        let state = self.state.get_mut(&job).ok_or_else(|| VideoError::Request("no such video job".into()))?;
        let picture = state.picture;
        let Some(planes) = state.slots.get(slot as usize).and_then(|s| picture.at(s.input)) else {
            return Err(VideoError::Request("the picture does not fit the reserved slot".into()));
        };
        // Invalidate before any write, including one that fails midway or
        // succeeds locally but cannot be dispatched. Repeats touch no slot.
        if !matches!(input, Input::Repeat(_)) {
            state.retained_slot = None;
        }
        let mut sparse = state.sparse.get_mut(slot as usize);
        if matches!(input, Input::Eight(_) | Input::Ten(_))
            && let Some(cache) = sparse.as_mut()
        {
            cache.invalidate();
        }
        match input {
            Input::Repeat(previous) => return Ok((VideoRequest::RepeatSurface { job, frame, slot, previous }, 0)),
            Input::Patch { previous, bytes, changes } => {
                for &[lo, hi] in &changes.spans {
                    let part = bytes.get(lo as usize..hi as usize).ok_or_else(|| VideoError::Request("surface patch out of range".into()))?;
                    write_at(self.exchange_file()?, planes[0].offset + u64::from(lo), part)?;
                }
                return Ok((VideoRequest::SurfacePatch { job, frame, slot, previous, spans: changes.spans }, changes.bytes));
            }
            Input::Surface(bytes) => {
                let Some(shared) = self.shared.as_mut() else { return Err(VideoError::Helper("the video helper has stopped".into())) };
                let offset = planes[0].offset;
                let written = if let Some(cache) = sparse {
                    cache.write(bytes, |start, part| write_at(&mut shared.file, offset + start as u64, part))? as u64
                } else {
                    write_at(&mut shared.file, offset, bytes)?;
                    picture.len
                };
                return Ok((VideoRequest::EncodeSurface { job, frame, slot, layout: picture.surface_layout() }, written));
            }
            Input::Eight(data) => {
                for (plane, bytes) in planes.into_iter().zip(data) {
                    write_at(self.exchange_file()?, plane.offset, bytes)?;
                }
            }
            Input::Ten(data) => {
                for (plane, samples) in planes.into_iter().zip(data) {
                    #[cfg(target_endian = "little")]
                    write_at(self.exchange_file()?, plane.offset, bytemuck::cast_slice(samples))?;
                    #[cfg(target_endian = "big")]
                    {
                        // Bound the byte swap buffer independently of the picture size.
                        let mut bytes = Vec::with_capacity(64 << 10);
                        let mut at = plane.offset;
                        for chunk in samples.chunks(32 << 10) {
                            self.check_stop()?;
                            bytes.clear();
                            bytes.extend(chunk.iter().flat_map(|s| s.to_le_bytes()));
                            write_at(self.exchange_file()?, at, &bytes)?;
                            at += bytes.len() as u64;
                        }
                    }
                }
            }
        }
        Ok((VideoRequest::EncodeFrame { job, frame, slot, planes }, picture.len))
    }

    fn read_at(&mut self, at: u64, len: u64) -> Result<Vec<u8>, VideoError> {
        let Some(s) = self.shared.as_mut() else { return Err(VideoError::Helper("the video helper has stopped".into())) };
        let io = |e: std::io::Error| VideoError::Request(format!("frame exchange: {e}"));
        let mut data = vec![0; usize::try_from(len).map_err(|_| VideoError::Request("a packet that large".into()))?];
        s.file.seek(SeekFrom::Start(at)).and_then(|_| s.file.read_exact(&mut data)).map_err(io)?;
        Ok(data)
    }
}

impl Drop for VideoHelper<'_> {
    fn drop(&mut self) {
        self.stop(false);
    }
}

fn reap_task(wait: impl FnOnce() -> std::io::Result<()> + Send + 'static, permits: Permits) -> Reap {
    Box::new(move || {
        if let Err(e) = wait() {
            log::warn!("video helper: could not confirm child exit: {e}");
            // Cannot prove teardown. Retain all credits until host exit.
            std::mem::forget(permits);
        }
    })
}

fn spawn_reaper(rx: Receiver<Reap>) -> std::io::Result<()> {
    std::thread::Builder::new().name("video-helper-reap".into()).spawn(move || run_reap(rx)).map(|_| ())
}

fn run_reap(rx: Receiver<Reap>) {
    if let Ok(task) = rx.recv() {
        task();
    }
}

// Spawn with only a receiver. If the OS refuses a new thread, we still
// own the child and can hand it to the existing writer as its last task.
fn dispatch_reap(task: Reap, fallback: Sender<Reap>, spawn: impl FnOnce(Receiver<Reap>) -> std::io::Result<()>) {
    let (tx, rx) = channel();
    let target = match spawn(rx) {
        Ok(()) => tx,
        Err(e) => {
            log::warn!("video helper: using writer to reap killed child: {e}");
            fallback
        }
    };
    if let Err(lost) = target.send(task) {
        // A worker panicked. Do not release admission without proof of exit.
        log::warn!("video helper: lost child reaper");
        std::mem::forget(lost.0);
    }
}

/// Poll once even at a zero timeout so an already exited child is reaped. Most
/// helpers exit promptly, but a slow exit should not keep a CPU busy.
fn poll_exit(mut running: impl FnMut() -> bool, mut remaining: impl FnMut() -> Duration, mut sleep: impl FnMut(Duration)) -> bool {
    let mut delay = Duration::from_micros(100);
    while running() {
        let left = remaining();
        if left.is_zero() {
            return false;
        }
        sleep(delay.min(left));
        delay = (delay * 2).min(Duration::from_millis(10));
    }
    true
}

fn align(n: u64) -> u64 {
    n.div_ceil(64) * 64
}

/// `count` slots from `base`, 64-byte aligned for helpers that map the file, and the end.
fn layout(base: u64, in_len: u64, out_len: u64, count: u64) -> (Vec<Slot>, u64) {
    let mut at = align(base);
    let slots = (0..count)
        .map(|_| {
            let slot = Slot { input: Region { offset: at, len: in_len }, out: Region { offset: align(at + in_len), len: out_len } };
            at = align(slot.out.offset + out_len);
            slot
        })
        .collect();
    (slots, at)
}

fn spawn(cmd: &mut Command, permits: Permits) -> Result<Conn, String> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window for the helper.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't start the video helper {:?}: {e}", cmd.get_program()))?;
    let (Some(stdin), Some(stdout), stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        reap_task(move || child.wait().map(|_| ()), permits)();
        return Err("the video helper's pipes are unavailable".into());
    };
    let (tx, rx) = sync_channel(REPLY_QUEUE);
    let reader = std::thread::Builder::new().name("video-helper-out".into()).spawn(move || {
        let mut out = BufReader::new(stdout);
        loop {
            let mut buf = vec![];
            match (&mut out).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Line::Closed);
                    return;
                }
                Ok(_) => match parse_stdout(&buf) {
                    Some(reply) => {
                        let reply = reply.map(|(reply, json)| {
                            let receipt = match &reply {
                                VideoReply::EncodeOpened { .. } | VideoReply::EncodeFlushed { .. } => json.to_owned(),
                                _ => String::new(),
                            };
                            let picture_claim =
                                matches!(&reply, VideoReply::EncodeOpened { .. } | VideoReply::EncodePackets { .. } | VideoReply::EncodeFlushed { .. })
                                    && probe::claims_picture_controls(json);
                            Incoming { reply, receipt, picture_claim }
                        });
                        let broken = reply.is_err();
                        if tx.send(Line::Reply(reply)).is_err() || broken {
                            return;
                        }
                    }
                    None => log::info!("video helper: {}", String::from_utf8_lossy(&buf).trim_end()),
                },
            }
        }
    });
    let (input, lines) = channel::<Vec<u8>>();
    let (done, written) = channel();
    let (fallback, pending) = channel();
    let writer = std::thread::Builder::new().name("video-helper-in".into()).spawn(move || {
        let mut stdin = stdin;
        for line in lines {
            let r = stdin.write_all(&line).and_then(|()| stdin.flush()).map_err(|e| e.to_string());
            let failed = r.is_err();
            if done.send(r).is_err() || failed {
                break;
            }
        }
        drop(stdin);
        drop(done);
        run_reap(pending);
    });
    if let Err(e) = reader.and(writer) {
        let _ = child.kill();
        reap_task(move || child.wait().map(|_| ()), permits)();
        return Err(format!("can't start a thread for the video helper: {e}"));
    }
    if let Some(err) = stderr {
        // Drained whatever it holds: a helper blocked on a full stderr pipe would hang.
        let _ = std::thread::Builder::new().name("video-helper-err".into()).spawn(move || {
            let mut r = BufReader::new(err);
            let mut buf = vec![];
            loop {
                buf.clear();
                match (&mut r).take(64 << 10).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => log::info!("video helper: {}", String::from_utf8_lossy(&buf).trim_end()),
                }
            }
        });
    }
    Ok(Conn { child, fallback, permits, input, written, rx })
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let body = s.trim_end_matches('=');
    let padding = s.len() - body.len();
    if padding > 2 || (padding > 0 && !s.len().is_multiple_of(4)) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in body.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // A last group of one character holds 6 bits, not a whole byte.
    (bits < 6).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_bit_validation_matches_scalar_at_every_lane_and_block_seam() {
        let cases = (0..8).flat_map(|offset| [16, 18, 20, 22].map(|len| (offset, len))).chain([(3, 65550)]);
        for (offset, len) in cases {
            let mut storage = vec![0; offset + len];
            let bytes = &mut storage[offset..];
            for (i, word) in bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                word.copy_from_slice(&(((i % 1024) as u16) << 6).to_le_bytes());
            }
            assert!(valid_p010(bytes));
            assert!(!valid_p010(&bytes[..len - 1]));
            for at in len.saturating_sub(22)..len {
                for bit in 0..8 {
                    bytes[at] ^= 1 << bit;
                    let valid = bytes.as_chunks::<2>().0.iter().all(|word| u16::from_le_bytes([word[0], word[1]]) & 63 == 0);
                    assert_eq!(valid_p010(bytes), valid, "offset {offset}, byte {at}, bit {bit}");
                    bytes[at] ^= 1 << bit;
                }
            }
        }
        let mut plane = vec![1023; 32770];
        for at in [0, 32767, 32768, 32769] {
            for bit in 0..16 {
                plane[at] ^= 1 << bit;
                assert_eq!(valid_planar_ten(&plane), plane.iter().all(|&s| s <= 1023));
                plane[at] ^= 1 << bit;
            }
        }
    }

    #[test]
    fn a_bridge_receipt_binds_the_requested_profile_and_rate() {
        let mut receipt: BridgeReceipt = serde_json::from_value(serde_json::json!({
            "job":1,"provider":"vaapi", "profile":"main10", "bit_depth":10, "probe_frames":11,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false}
        }))
        .unwrap();
        assert!(receipt.confirmed_request("VAAPI", "main10", 10, 4000).is_some());
        assert!(receipt.confirmed_request("QSV", "main10", 10, 4000).is_none());
        assert!(receipt.confirmed_request("VAAPI", "main", 8, 4000).is_none());
        assert!(receipt.confirmed_request("VAAPI", "main10", 10, 8000).is_none());
        receipt.requested_rate.mode = "cbr".into();
        assert!(receipt.confirmed_request("VAAPI", "main10", 10, 4000).is_none());
        receipt.requested_rate.peak_kbps = 4000;
        receipt.requested_rate.buffer_kbits = 4000;
        assert!(receipt.confirmed_request("VAAPI", "main10", 10, 4000).is_some());
    }

    #[test]
    fn a_pipe_cannot_promote_a_rate_request_to_a_driver_observation() {
        let mut reply = serde_json::json!({
            "job":1,"provider":"qsv","profile":"main","bit_depth":8,"probe_frames":3,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "applied_rate":null,"rate_readback":null
        });
        assert!(serde_json::from_value::<BridgeReceipt>(reply.clone()).is_ok());
        for key in ["applied_rate", "rate_readback"] {
            reply[key] = reply["requested_rate"].clone();
            assert!(serde_json::from_value::<BridgeReceipt>(reply.clone()).is_err());
            assert!(probe::claims_bridge(&serde_json::json!({(key): "vbr"}).to_string()));
            reply[key] = serde_json::Value::Null;
        }
    }

    #[test]
    fn a_fixed_qp_echo_cannot_replace_probe_samples_or_claim_driver_readback() {
        let mut receipt: BridgeReceipt = serde_json::from_value(serde_json::json!({
            "job":1,"provider":"nvenc", "profile":"main", "bit_depth":8, "probe_frames":11,
            "requested_rate":{"mode":"cqp","hevc_cqp":21,"average_kbps":0,"peak_kbps":0,"buffer_kbits":0,"driver_readback":false}
        }))
        .unwrap();
        let probe = |r: &BridgeReceipt| r.cqp_probe("NVENC", "main", 8, 21);
        assert!(probe(&receipt).is_none());
        receipt.cqp_probe = Some(["AQ==".into(), "Ag==".into(), "Aw==".into()]);
        assert!(probe(&receipt).is_some());
        assert!(receipt.cqp_probe("NVENC", "main", 8, 20).is_none());
        receipt.requested_rate.driver_readback = true;
        assert!(probe(&receipt).is_none());
        receipt.requested_rate.driver_readback = false;
        receipt.requested_rate.average_kbps = 1000;
        assert!(probe(&receipt).is_none());
    }

    #[test]
    fn cancelled_startup_retains_the_host_reservation_until_reaped() {
        check_reap(spawn_reaper);
        check_reap(|_| Err(std::io::ErrorKind::WouldBlock.into()));
    }

    fn check_reap(spawn: impl FnOnce(Receiver<Reap>) -> std::io::Result<()>) {
        let (release, released) = channel();
        let (entered, waiting) = channel();
        let (exit, child) = channel();
        struct Reservation(Sender<()>);
        impl Drop for Reservation {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let _peer = fleet::SessionSlot::acquire().unwrap();
        let task = reap_task(
            move || {
                entered.send(()).unwrap();
                child.recv().unwrap();
                Ok(())
            },
            Permits { engine: None, _session: Some(fleet::SessionSlot::acquire().unwrap()), reservation: Some(Arc::new(Reservation(release))) },
        );
        let (fallback, pending) = channel();
        let writer = std::thread::spawn(move || run_reap(pending));
        dispatch_reap(task, fallback, spawn);
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(released.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        assert!(matches!(fleet::SessionSlot::acquire(), Err(VideoError::EngineBusy)));
        exit.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.join().unwrap();
        assert!(fleet::SessionSlot::acquire().is_ok());
    }

    #[test]
    fn stop_polls_back_off_and_never_sleep_past_the_remaining_budget() {
        let mut waits = vec![];
        let mut polls = [true, true, true, false].into_iter();
        assert!(poll_exit(|| polls.next().unwrap(), || Duration::from_secs(1), |d| waits.push(d)));
        assert!(waits[0] < waits[1] && waits[1] < waits[2]);

        let mut left = [Duration::from_nanos(1), Duration::ZERO].into_iter();
        assert!(!poll_exit(|| true, || left.next().unwrap(), |d| waits.push(d)));
        assert_eq!(waits.last(), Some(&Duration::from_nanos(1)));
        assert!(poll_exit(|| false, || Duration::ZERO, |_| panic!("already exited")));
        assert!(!poll_exit(|| true, || Duration::ZERO, |_| panic!("no time left")));
    }

    #[test]
    fn base64_decodes_with_and_without_padding_and_refuses_other_characters() {
        assert_eq!(base64_decode("AQID"), Some(vec![1, 2, 3]));
        assert_eq!(base64_decode("AQI="), Some(vec![1, 2]));
        assert_eq!(base64_decode("AQ"), Some(vec![1]));
        assert_eq!(base64_decode("+/8="), Some(vec![0xfb, 0xff]));
        assert_eq!(base64_decode("AQ!D"), None);
        assert_eq!(base64_decode("A"), None);
        assert_eq!(base64_decode("AQIDB"), None);
        assert_eq!(base64_decode("AQ=="), Some(vec![1]));
        for padding_only in ["=", "====", "A===", "AQ===", "AQ=D"] {
            assert_eq!(base64_decode(padding_only), None, "{padding_only}");
        }
    }

    #[test]
    fn a_timeout_too_long_to_represent_does_not_panic() {
        assert!(deadline(Duration::MAX) > Instant::now());
        assert!(deadline(Duration::ZERO) <= Instant::now());
    }

    /// The planes tile the slot's `in` region exactly, in Y, U, V order, so a helper that reads
    /// them reads the whole picture and nothing else.
    #[test]
    fn planes_fill_the_picture_region_without_gaps() {
        let layout = PictureLayout::new(Codec::H264, "high", 1920, 1080).unwrap();
        let [y, u, v] = layout.at(Region { offset: 640, len: layout.len }).unwrap();
        assert_eq!(y.offset, 640);
        assert_eq!(u.offset, y.offset + y.len);
        assert_eq!(v.offset, u.offset + u.len);
        assert_eq!(y.len + u.len + v.len, 1920 * 1080 * 3 / 2);
        assert_eq!(u.size, [960, 540]);
    }

    #[test]
    fn slots_are_aligned_and_do_not_overlap() {
        let (slots, end) = layout(10, 1000, 300, 3);
        let mut regions: Vec<Region> = slots.iter().flat_map(|s| [s.input, s.out]).collect();
        regions.sort_by_key(|r| r.offset);
        assert!(regions.iter().all(|r| r.offset % 64 == 0));
        assert!(regions.windows(2).all(|w| w[0].end().is_some_and(|e| e <= w[1].offset)));
        assert!(regions.last().and_then(Region::end).is_some_and(|e| e <= end));
    }
}
