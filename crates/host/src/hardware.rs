//! Exports through a hardware video helper (`docs/video-helper-protocol.md`) or, on Linux, through a
//! software encoder the operator installed (`hardware/software.rs`).
//!
//! Native CLI renders can explicitly name trusted executables in preference order.
//! Native sessions can use a calibrated bundled helper. Projects cannot supply programs.

pub(crate) mod automatic;
mod hold;
mod intel;
mod intent;
mod nvenc;
mod requirement;
#[cfg(target_os = "linux")]
mod software;
#[cfg(target_os = "linux")]
pub use software::dmabuf;
#[cfg(target_os = "linux")]
pub use software::link::{HelperLinker, LinkedShot, PreparedShot, ShotInput};
#[cfg(target_os = "linux")]
pub use software::reordered::{inspect_reordered_av1, reordered_av1_trial};
mod vt;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use effectcraft_engine::project::render_queue::{EncoderProbe, OutputFormat};
use effectcraft_engine::render_queue::LocalFuture;
use effectcraft_engine::{ExportJob, ExportResult, Exporter};
use effectcraft_export::{ExportError, HardwareCodec, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, HardwareVideo};
use effectcraft_helper_host::video::client::{EncodeParams, EncodedPacket, Opened, Options, Picture, VideoError, VideoHelper};
use effectcraft_helper_host::video::vt::Point;
use effectcraft_helper_host::video::wire::{Codec, Colour, ColourRange, HELPER_ARG, NvencCq};

use self::requirement::Requirement;
use crate::FileExporter;

/// The most an export's exchange file may take: two pictures with room for their packets, and the
/// packets of the frames the encoder holds back.
const MAX_EXCHANGE: u64 = 256 << 20;

/// Look only beside the running application. The caller supplies its trusted
/// executable directory, never a project directory or the working directory.
pub fn installed_helper_path(exe_dir: &Path) -> Option<PathBuf> {
    if !exe_dir.is_absolute() {
        return None;
    }
    effectcraft_helper_host::video::find_video_helper_in(exe_dir)
}

/// Opt in to the bundled helper. Finding a file says nothing about device
/// support. The same handshake and session negotiation run when the job opens.
pub fn installed_video_helper(exe_dir: &Path) -> Option<VideoHelperEncoder> {
    let program = installed_helper_path(exe_dir)?;
    Some(VideoHelperEncoder::new(move || {
        let mut cmd = Command::new(&program);
        cmd.arg(HELPER_ARG);
        cmd
    }))
}

/// The API an operator expects a trusted video helper to advertise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoProvider {
    VideoToolbox,
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    MediaFoundation,
    D3d12Va,
}

impl VideoProvider {
    fn name(self) -> &'static str {
        match self {
            Self::VideoToolbox => "VideoToolbox",
            Self::Nvenc => "NVENC",
            Self::Amf => "AMF",
            Self::Qsv => "QSV",
            Self::Vaapi => "VAAPI",
            Self::MediaFoundation => "MF",
            Self::D3d12Va => "D3D12VA",
        }
    }

    fn tuning_parts(self, mode: &str) -> Option<(&str, &str)> {
        let point = match self {
            Self::Nvenc if mode == "b1-default-vbr" => mode.strip_prefix("b1-")?,
            Self::Vaapi if cfg!(target_os = "linux") => mode.strip_prefix("surface-")?,
            Self::Amf | Self::Qsv => mode.strip_prefix("hold-").or_else(|| mode.strip_prefix("clone-")).or_else(|| mode.strip_prefix("b1-")).unwrap_or(mode),
            _ => return None,
        };
        point.split_once('-')
    }

    fn advertised(api: &str) -> Option<Self> {
        [Self::VideoToolbox, Self::Nvenc, Self::Amf, Self::Qsv, Self::Vaapi, Self::MediaFoundation, Self::D3d12Va]
            .into_iter()
            .find(|p| p.name().eq_ignore_ascii_case(api))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RatePolicy {
    Plain,
    Intent,
    FixedQp,
    HeldQp,
    NvencTarget,
}

/// A trusted native helper. The command must name an absolute path and speak
/// the video helper protocol. No executable is discovered or fetched.
pub struct VideoAdapter {
    calibration: Option<std::sync::Arc<effectcraft_helper_host::video::client::InstalledCalibration>>,
    probe: bool,
    mf_compact: bool,
    mf_b1: bool,
    nvenc_auto: bool,
    nvenc_tail: bool,
    movie_hold: bool,
    provider: Option<VideoProvider>,
    command: Box<dyn Fn() -> Command + Send + Sync>,
    intel: Option<intel::Trial>,
    mode: Option<String>,
    vt_points: Option<Vec<Point>>,
    policy: RatePolicy,
    /// Run this encoder program itself instead of a helper.
    #[cfg(target_os = "linux")]
    software: Option<software::Software>,
}

impl VideoAdapter {
    pub fn new(provider: VideoProvider, command: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self { provider: Some(provider), ..Self::unnamed(command) }
    }

    /// Bind this trusted bridge to one API per child and require live probe
    /// evidence. VT uses the existing exact rate-v1 trial instead.
    pub fn probe(provider: VideoProvider, command: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self { probe: true, ..Self::new(provider, command) }
    }

    fn unnamed(command: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self {
            calibration: None,
            probe: false,
            mf_compact: false,
            mf_b1: false,
            nvenc_auto: false,
            nvenc_tail: false,
            movie_hold: false,
            provider: None,
            command: Box::new(command),
            intel: None,
            mode: None,
            vt_points: None,
            policy: RatePolicy::Plain,
            #[cfg(target_os = "linux")]
            software: None,
        }
    }

    /// `None`: `api` does not name a software encoder.
    #[cfg(target_os = "linux")]
    fn software(api: &str, program: &str) -> Option<Result<Self, String>> {
        let path = PathBuf::from(program);
        let adapter = |software| Self { software: Some(software), ..Self::unnamed(move || Command::new(&path)) };
        Some(software::Software::parse(api, program)?.map(adapter))
    }

    #[cfg(not(target_os = "linux"))]
    fn software(api: &str, _: &str) -> Option<Result<Self, String>> {
        let name = api.split('@').next().unwrap_or(api);
        let known = [
            "svt-av1",
            "svt-av1-offline",
            "svt-av1-scene",
            "svt-av1-grain8",
            "svt-av1-scene-grain",
            "ffmpeg-aom-rt8",
            "ffmpeg-x265",
            "ffmpeg-x265-10",
            "ffmpeg-shm-rt8",
            "ffmpeg-shm-rt8-hold",
            "aom-av1",
            "aom-av1-luma-grain",
            "aom-av1-rt10",
            "aom-av1-rt10-loop",
            "aom-av1-good6",
            "aom-av1-rt8-screen",
            "aom-av1-rt10-screen",
            "aom-av1-rt10-auto",
            "aom-av1-good6-screen",
            "kvazaar",
            "kvazaar-screen",
            "kvazaar-screen-loop",
            "kvazaar-intra",
            "kvazaar-holds",
            "kvazaar-b8",
            "kvazaar-wpp",
            "kvazaar-tiles",
            "svt-shm-p4",
            "svt-shm-p6",
            "svt-shm-p8",
            "svt-shm-p8-hold",
            "svt-shm-p8-card",
            "svt-shm-p10",
        ]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name));
        (known || name.to_ascii_lowercase().starts_with("aom-av1-sr")).then(|| Err("installed software encoders run on Linux only".into()))
    }

    #[cfg(target_os = "linux")]
    fn accepts_odd_av1(&self) -> bool {
        self.software.as_ref().and_then(software::Software::fixed_denom).is_some()
    }

    /// Whether this adapter requires a live probe of a named hardware API.
    /// This describes the request. Only a successful open can report the actual encoder.
    pub fn requires_hardware_probe(&self) -> bool {
        self.probe && self.provider.is_some()
    }

    /// What the log calls it. `None` for the protocol example's helper, which has no name.
    fn label(&self) -> Option<&'static str> {
        #[cfg(target_os = "linux")]
        if let Some(software) = &self.software {
            return Some(software.name());
        }
        self.provider.map(VideoProvider::name)
    }

    /// Whether it can be asked for a raw VideoToolbox quality point.
    fn takes_vt_quality(&self) -> bool {
        match self.provider {
            Some(provider) => provider == VideoProvider::VideoToolbox,
            None => self.label().is_none(),
        }
    }

    /// Keep raw paths and untrusted reply text out of the selected encoder's receipt.
    /// The standalone protocol example still gives its developer the original diagnostic.
    fn refusal(&self, error: VideoError) -> HardwareRefusal {
        let why = match error {
            VideoError::Stopped => return HardwareRefusal::Stopped,
            e if self.provider.is_none() => e.to_string(),
            VideoError::Job { code, .. } => format!("refused ({code:?})"),
            VideoError::Uncalibrated => "no matching hardware quality calibration".into(),
            VideoError::EngineBusy => "hardware video bridge already reserved".into(),
            VideoError::DeviceBlocked => "device blocked after repeated helper failures, retry in Settings".into(),
            VideoError::CachedUnsupported => "recent probe refused the same settings (Unsupported)".into(),
            VideoError::CachedTimeout => "recent probe timed out with the same settings, retry in Settings".into(),
            VideoError::ProbeDenied => "video probe denied by operator policy".into(),
            VideoError::Helper(_) => "blocked, stopped or invalid reply".into(),
            VideoError::Request(_) => "could not start or reserve exchange space".into(),
        };
        HardwareRefusal::Declined(why)
    }

    pub fn at(provider: VideoProvider, program: PathBuf) -> Result<Self, String> {
        if !program.is_absolute() {
            return Err("a video helper needs an absolute executable path".into());
        }
        Ok(Self::new(provider, move || {
            let mut cmd = Command::new(&program);
            cmd.arg(HELPER_ARG);
            cmd
        }))
    }
}

impl std::str::FromStr for VideoAdapter {
    type Err = String;

    fn from_str(spec: &str) -> Result<Self, String> {
        let (api, path) = spec.split_once('=').ok_or("expected API=ABSOLUTE_PATH for the video helper")?;
        if let Some(name) = api.strip_suffix("-probe") {
            if name.eq_ignore_ascii_case("nvenc-tail") {
                return Ok(Self { nvenc_tail: true, probe: true, ..Self::at(VideoProvider::Nvenc, path.into())? });
            }
            let mf_hold = name.eq_ignore_ascii_case("mf-hold");
            let mf_compact = mf_hold || name.eq_ignore_ascii_case("mf-compact");
            let mf_b1 = name.eq_ignore_ascii_case("mf-b1");
            let vaapi_hold = name.eq_ignore_ascii_case("vaapi-hold");
            let provider = if vaapi_hold {
                if !cfg!(target_os = "linux") {
                    return Err("VAAPI hold requires Linux".into());
                }
                VideoProvider::Vaapi
            } else if mf_compact || mf_b1 {
                VideoProvider::MediaFoundation
            } else if name.eq_ignore_ascii_case("vt") {
                VideoProvider::VideoToolbox
            } else {
                VideoProvider::advertised(name)
                    .ok_or("expected vt, nvenc, amf, qsv, vaapi, vaapi-hold, d3d12va, mf, mf-b1, mf-compact or mf-hold for a live video probe")?
            };
            if matches!(provider, VideoProvider::MediaFoundation | VideoProvider::D3d12Va) && !cfg!(windows) {
                return Err("MF and D3D12VA probes require Windows".into());
            }
            return Ok(Self { probe: true, mf_compact, mf_b1, movie_hold: mf_hold || vaapi_hold, ..Self::at(provider, path.into())? });
        }
        if api.eq_ignore_ascii_case("nvenc-auto") {
            return Ok(Self { nvenc_auto: true, probe: true, ..Self::at(VideoProvider::Nvenc, path.into())? });
        }
        if api.eq_ignore_ascii_case("nvenc-cq") {
            return Ok(Self { policy: RatePolicy::NvencTarget, ..Self::at(VideoProvider::Nvenc, path.into())? });
        }
        if api.eq_ignore_ascii_case("vt-rate-v1") {
            return Self::calibrated_vt(path);
        }
        // A mode fixes both the speed control and the rate policy. Keep
        // older, bitrate-only Intel selectors and generic CQP independent.
        if let Some((name, mode)) = api.split_once('-')
            && let Some(provider) = VideoProvider::advertised(name)
            && let Some((preset, control)) = provider.tuning_parts(mode)
        {
            let valid = match provider {
                VideoProvider::Nvenc => preset == "default" && mode == "b1-default-vbr",
                VideoProvider::Vaapi | VideoProvider::Qsv => intel::Trial::parse(preset).is_some(),
                VideoProvider::Amf => matches!(preset, "speed" | "balanced" | "quality"),
                _ => false,
            };
            if !valid {
                return Err("expected Intel QSV or Linux VAAPI surface lp1..lp7 or std1..std7, or AMF speed, balanced or quality".into());
            }
            // Hold replay lives above the helper. Its probe and receipt
            // must still match the corresponding unmodified fixed-QP mode.
            if mode.starts_with("b1-") && control != "vbr" {
                return Err("B1 trials require VBR".into());
            }
            let policy = match (control, mode.starts_with("hold-")) {
                ("vbr", false) => RatePolicy::Intent,
                ("cqp", false) => RatePolicy::FixedQp,
                ("cqp", true) => RatePolicy::HeldQp,
                ("vbr", true) => return Err("held surface replay requires cqp".into()),
                _ => return Err("expected vbr or cqp after the encoder preset".into()),
            };
            return Ok(Self { mode: Some(mode.strip_prefix("hold-").unwrap_or(mode).into()), policy, ..Self::at(provider, path.into())? });
        }
        if let Some((name, suffix)) = api.split_once('-')
            && matches!(VideoProvider::advertised(name), Some(VideoProvider::Qsv | VideoProvider::Vaapi))
            && let Some(trial) = intel::Trial::parse(suffix)
        {
            // Reuse the guarded bitrate path. The literal intent suffix
            // cannot itself parse as a speed trial.
            let mut adapter: Self = format!("{name}-intent={path}").parse()?;
            adapter.intel = Some(trial);
            return Ok(adapter);
        }
        if let Some(adapter) = Self::software(api, path) {
            return adapter;
        }
        let (api, policy) = if let Some(base) = api.strip_suffix("-intent") {
            (base, RatePolicy::Intent)
        } else if let Some(base) = api.strip_suffix("-cqp") {
            (base, RatePolicy::FixedQp)
        } else {
            (api, RatePolicy::Plain)
        };
        let provider = if api.eq_ignore_ascii_case("vt") {
            VideoProvider::VideoToolbox
        } else {
            VideoProvider::advertised(api).ok_or(
                "expected vt, vt-rate-v1, nvenc, amf, qsv, vaapi, svt-av1, svt-av1-offline, svt-av1-scene, svt-av1-grain8, svt-av1-scene-grain, ffmpeg-aom-rt8, ffmpeg-shm-rt8, ffmpeg-shm-rt8-hold, ffmpeg-x265, ffmpeg-x265-10, aom-av1, aom-av1-luma-grain, aom-av1-rt10, aom-av1-rt10-loop, aom-av1-good6, aom-av1-sr9..16, aom-av1-rt8-screen, aom-av1-rt10-screen, aom-av1-rt10-auto, aom-av1-good6-screen, kvazaar, kvazaar-screen, kvazaar-screen-loop, kvazaar-intra, kvazaar-holds, kvazaar-b8, kvazaar-wpp or kvazaar-tiles for the video helper",
            )?
        };
        if provider == VideoProvider::D3d12Va && (!cfg!(windows) || policy == RatePolicy::Plain) {
            return Err("use d3d12va-probe, d3d12va-intent or d3d12va-cqp on Windows".into());
        }
        if provider == VideoProvider::MediaFoundation {
            return Err("use mf-probe for a verified D3D11 round trip".into());
        }
        if policy == RatePolicy::FixedQp && provider == VideoProvider::VideoToolbox {
            return Err("fixed QP requires nvenc, amf, qsv, d3d12va or vaapi".into());
        }
        let mut adapter = Self::at(provider, path.into())?;
        adapter.policy = policy;
        Ok(adapter)
    }
}

pub struct VideoHelperEncoder {
    // Set only by the trusted installed-fleet loader.
    automatic_history: bool,
    requirement: Requirement,
    adapters: Vec<VideoAdapter>,
    pub options: Options,
    /// Restrict helper admission to direct imports from the render device.
    /// The current exchange-file protocol cannot satisfy this requirement.
    pub require_device_surface: bool,
    /// Opt in to the VT helper experiment. The original bitrate remains the software fallback.
    pub vt_quality_permille: Option<u16>,
    /// Allow cached software video after a pre-render open refusal, including
    /// independent HEVC and AV1 groups in constant-quality mode.
    /// On by default. This never creates a disk cache.
    pub fallback_history: bool,
    /// Shared across every startup attempt for this movie.
    pub start_timeout: Duration,
}

impl VideoHelperEncoder {
    /// Single unpinned helper for the protocol example, including software stand-ins.
    pub fn new(command: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self::configured(vec![VideoAdapter::unnamed(command)])
    }

    /// Try one explicit path at a time, in order. Only hardware-confirmed jobs and the software
    /// encoders named as such qualify.
    pub fn from_adapters(adapters: Vec<VideoAdapter>) -> Result<Self, String> {
        if !(1..=5).contains(&adapters.len()) {
            return Err("supply between one and five video helpers".into());
        }
        if adapters.len() > 1 && adapters.iter().any(|a| a.vt_points.is_some()) {
            return Err("VT rate v1 needs one helper and one calibration table, with no alternate rate policies".into());
        }
        Ok(Self::configured(adapters))
    }

    fn configured(adapters: Vec<VideoAdapter>) -> Self {
        let load_timeout = Duration::from_secs(60);
        let fallback_history = std::env::var_os("EFFECTCRAFT_FALLBACK_HISTORY").is_none_or(|v| v == "1");
        Self {
            adapters,
            automatic_history: false,
            requirement: Requirement::Optional,
            require_device_surface: std::env::var_os("EFFECTCRAFT_HW_REQUIRE_DEVICE_SURFACE").is_some_and(|v| v == "1"),
            options: Options { load_timeout, ..Options::default() },
            start_timeout: Duration::from_secs(30),
            vt_quality_permille: None,
            fallback_history,
        }
    }
}

fn running(stop: Option<&AtomicBool>) -> Result<(), HardwareRefusal> {
    if stop.is_some_and(|s| s.load(Ordering::Relaxed)) { Err(HardwareRefusal::Stopped) } else { Ok(()) }
}

fn failure(e: VideoError) -> ExportError {
    match e {
        VideoError::Stopped => ExportError::Cancelled,
        other => ExportError::Encode(format!("hardware encoding failed: {other}")),
    }
}

impl HardwareVideo for VideoHelperEncoder {
    fn requires_hardware_api(&self) -> bool {
        !self.requirement.allows_fallback()
    }

    fn prefer_complete_history(&self) -> bool {
        self.automatic_history && self.fallback_history && !self.require_device_surface
    }

    #[cfg(target_os = "linux")]
    fn accepts_odd_av1(&self) -> bool {
        self.adapters.iter().any(VideoAdapter::accepts_odd_av1)
    }

    fn fallback_history(&self) -> bool {
        self.fallback_history
    }

    fn open<'a>(&'a self, r: &HardwareRequest, stop: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_hold_hint(r, stop, &|_| false)
    }

    fn open_with_hold_hint<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_picture_hints(r, stop, one_picture, &|_| 0)
    }

    fn open_with_picture_hints<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
        tail: &dyn Fn(Duration) -> u64,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_scene_hints(r, stop, one_picture, tail, &|| false)
    }

    fn open_with_scene_hints<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
        tail: &dyn Fn(Duration) -> u64,
        screen_graphics: &dyn Fn() -> bool,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_scene(r, stop, SceneHints::new(nvenc::Scene::Unknown, false, one_picture, tail, screen_graphics))
    }
}

#[derive(Clone, Copy)]
struct SceneHints<'a> {
    one_picture: &'a dyn Fn(Duration) -> bool,
    nvenc: nvenc::Scene,
    tail: &'a dyn Fn(Duration) -> u64,
    #[cfg(target_os = "linux")]
    graphics: bool,
    #[cfg(target_os = "linux")]
    screen_graphics: &'a dyn Fn() -> bool,
}

impl<'a> SceneHints<'a> {
    fn new(
        nvenc: nvenc::Scene,
        _graphics: bool,
        one_picture: &'a dyn Fn(Duration) -> bool,
        tail: &'a dyn Fn(Duration) -> u64,
        _screen_graphics: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            nvenc,
            one_picture,
            tail,
            #[cfg(target_os = "linux")]
            graphics: _graphics,
            #[cfg(target_os = "linux")]
            screen_graphics: _screen_graphics,
        }
    }
}

/// The validated rate plan for one adapter attempt, or a job a calibrated
/// VT point already opened during validation.
#[derive(Clone, Copy)]
struct AdapterPlan {
    codec: Codec,
    profile: &'static str,
    b1: bool,
    plan: Option<intent::Plan>,
    cqp: Option<u8>,
    cq: Option<NvencCq>,
}

enum AdapterStart<'a> {
    Done(Box<Job<'a>>),
    Ready(AdapterPlan),
}

fn adapter_command(
    adapter: &VideoAdapter,
    selection: Option<nvenc::Selection>,
    launch: nvenc::Launch,
    cq: Option<NvencCq>,
    vt_quality_permille: Option<u16>,
    profile: &str,
    frames: u64,
) -> Command {
    let mut command = (adapter.command)();
    if let Some(selection) = selection {
        // The helper client snapshots this child setting for the probe
        // cache key and checks its exact receipt before returning a job.
        command.env("EFFECTCRAFT_NVENC_TRIAL", selection.trial).env("EFFECTCRAFT_HW_RATE", "vbr").env("EFFECTCRAFT_HW_BFRAMES", "0");
    }
    if let nvenc::Launch::Tail(held) = launch {
        command.arg(format!("--nvenc-tail={}:{held}", frames));
        command.env("EFFECTCRAFT_HW_RATE", "vbr").env("EFFECTCRAFT_HW_BFRAMES", "0");
    }
    if let Some(trial) = adapter.intel {
        command.arg(trial.argument());
    }
    if adapter.mf_b1 {
        command.arg("--mf-b1");
    } else if adapter.movie_hold {
        let api = if adapter.mf_compact { "mf" } else { "vaapi" };
        command.arg(format!("--{api}-hold={}", frames));
    } else if adapter.mf_compact {
        command.arg("--mf-compact");
    }
    if let Some(mode) = &adapter.mode {
        command.arg(format!("--encode-mode={mode}"));
    }
    if let Some(q) = vt_quality_permille {
        command.arg(format!("--vt-quality-permille={q}"));
    }
    // This export only opens one profile. Older helpers can ignore
    // the hint and run full capability discovery as before.
    if adapter.provider == Some(VideoProvider::VideoToolbox) {
        command.env("EFFECTCRAFT_VT_PROBE_PROFILE", profile);
    }
    if (adapter.probe || adapter.intel.is_some() || adapter.mode.is_some() || cq.is_some() || adapter.provider == Some(VideoProvider::D3d12Va))
        && let Some(provider) = adapter.provider
    {
        command.env("EFFECTCRAFT_HW_PROVIDER", provider.name().to_ascii_lowercase());
    }
    command
}

fn describe_rate(
    description: String,
    adapter: &VideoAdapter,
    r: &HardwareRequest,
    ready: &AdapterPlan,
    api: Option<VideoProvider>,
    opened: &Opened,
    helper: &VideoHelper<'_>,
) -> Result<String, HardwareRefusal> {
    Ok(if let (Some(p), Some(target)) = (ready.plan, ready.cq) {
        format!(
            "{description}, HEVC VBR target quality {} requested, peak {} kbps requested, repeatable probe size response, 5% guard around {} estimated video bytes, quality and driver settings unverified",
            target.quality, target.peak_kbps, p.bytes
        )
    } else if let (Some(p), Some(qp)) = (ready.plan, ready.cqp) {
        format!(
            "{description}, fixed luma QP {qp} requested and observed in probe, 5% size guard around {} estimated video bytes, no ROI requested, driver controls unverified",
            p.bytes
        )
    } else if let Some(p) = ready.plan {
        let mode = adapter
            .provider
            .and_then(|provider| opened.bridge.as_ref()?.confirmed_request(provider.name(), ready.profile, r.bit_depth, p.average))
            .ok_or_else(|| HardwareRefusal::Declined("missing or inconsistent provider rate receipt".into()))?;
        let limits = if mode == "VBR" && adapter.mode.is_some() {
            let peak = p.average * 2;
            format!(", requested peak {peak} kbps and buffer {peak} kbits")
        } else {
            String::new()
        };
        format!(
            "{description}, {}-bit, {mode} request {} kbps{limits}, 5% video size guard, no ROI requested, driver controls unverified",
            r.bit_depth, p.average
        )
    } else if api == Some(VideoProvider::VideoToolbox) {
        if helper.vt_settings_confirmed() {
            format!("{description}, VT rate and timing read back at open")
        } else {
            format!("{description}, VT bitrate requested, no VT property audit")
        }
    } else if let Some(provider) = adapter.provider.filter(|p| *p != VideoProvider::VideoToolbox) {
        let mode = opened.bridge.as_ref().and_then(|receipt| receipt.confirmed_request(provider.name(), ready.profile, r.bit_depth, r.bitrate_kbps));
        let control = mode.unwrap_or("bitrate");
        format!("{description}, {control} request {} kbps, no ROI requested, driver controls unverified", r.bitrate_kbps)
    } else {
        description
    })
}

impl VideoHelperEncoder {
    fn open_scene<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        hints: SceneHints<'_>,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        running(stop)?;
        if self.adapters.is_empty() {
            return Err(HardwareRefusal::Declined("bundled video helper lacks a valid quality calibration".into()));
        }
        // A packed layout or a host-readable lease proves neither device
        // identity nor a release fence. Decline before even probing a helper.
        if self.require_device_surface {
            return Err(HardwareRefusal::Declined("video helpers require host bytes and cannot import a render-device surface".into()));
        }
        if self.vt_quality_permille.is_some_and(|q| !(1..=1000).contains(&q)) {
            return Err(HardwareRefusal::Declined("VT quality must be from 1 to 1000".into()));
        }
        let Some(deadline) = Instant::now().checked_add(self.start_timeout) else {
            return Err(HardwareRefusal::Declined("invalid video helper startup timeout".into()));
        };
        let mut declined = Vec::new();
        let eligible = self.adapters.iter().filter(|a| {
            #[cfg(target_os = "linux")]
            if !r.width.is_multiple_of(2) || !r.height.is_multiple_of(2) {
                return self.vt_quality_permille.is_none() && r.codec == HardwareCodec::Av1 && a.accepts_odd_av1();
            }
            self.vt_quality_permille.is_none() || a.takes_vt_quality()
        });
        let eligible = if self.automatic_history {
            if r.quality.is_some() {
                return Err(HardwareRefusal::Declined("bundled calibration requires bitrate control".into()));
            }
            let ranked = automatic::candidates(eligible, *r);
            if ranked.is_empty() {
                return Err(HardwareRefusal::Declined("no bundled calibration for this movie".into()));
            }
            ranked
        } else {
            eligible.collect()
        };
        let mut left = eligible.len() as u32;
        if left == 0 {
            let why =
                if self.vt_quality_permille.is_some() { "VT quality requires a VideoToolbox helper" } else { "no video helper accepts this picture geometry" };
            return Err(HardwareRefusal::Declined(why.into()));
        }
        for adapter in eligible {
            running(stop)?;
            // Reserve time for later providers even when the first hangs. Unused
            // time carries forward. The list is bounded and includes this attempt.
            let now = Instant::now();
            let budget = deadline.saturating_duration_since(now) / left;
            left -= 1;
            if budget.is_zero() {
                declined.push("no startup time remaining".into());
                break;
            }
            let by = now + budget;
            if adapter.movie_hold {
                let vaapi = adapter.provider == Some(VideoProvider::Vaapi);
                let api = if vaapi { "VAAPI" } else { "MF" };
                let format = match (r.codec, r.bit_depth) {
                    (HardwareCodec::H264 | HardwareCodec::Hevc, 8) => true,
                    (HardwareCodec::Hevc, 10) => vaapi,
                    _ => false,
                };
                if !format || r.quality.is_some() || !(2..=600).contains(&r.frames) {
                    declined.push(format!("{api} hold requires 2 to 600 supported H.264 or HEVC bitrate frames"));
                    continue;
                }
                if !(hints.one_picture)(by.saturating_duration_since(Instant::now())) {
                    declined.push(format!("{api} hold could not establish one static CPU picture"));
                    continue;
                }
                running(stop)?;
                if Instant::now() >= by {
                    declined.push(format!("{api} hold preflight timed out"));
                    continue;
                }
            }
            let earlier = if declined.is_empty() { String::new() } else { format!(", earlier attempts declined ({})", declined.join(", ")) };
            let result = self.try_any(adapter, r, by, stop, &earlier, hints);
            running(stop)?;
            match result {
                Ok(job) => return Ok(job),
                Err(HardwareRefusal::Stopped) => return Err(HardwareRefusal::Stopped),
                Err(HardwareRefusal::Declined(why)) => {
                    let Some(name) = adapter.label() else { return Err(HardwareRefusal::Declined(why)) };
                    let reason = if Instant::now() >= by { "startup timed out" } else { &why };
                    declined.push(format!("{name} {reason}"));
                }
            }
        }
        running(stop)?;
        Err(HardwareRefusal::Declined(declined.join(", ")))
    }

    fn try_any<'a>(
        &self,
        adapter: &VideoAdapter,
        r: &HardwareRequest,
        by: Instant,
        stop: Option<&'a AtomicBool>,
        earlier: &str,
        hints: SceneHints<'_>,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        #[cfg(target_os = "linux")]
        if let Some(software) = &adapter.software {
            return software.open(r, by, stop, earlier, hints);
        }
        let launch = nvenc::Launch::choose(adapter, r, hints.nvenc, hints.tail, by)?;
        running(stop)?;
        let mut job = self.try_adapter(adapter, r, by, stop, launch)?;
        if let Some(trial) = adapter.intel {
            let receipt = job.opened.bridge.as_ref().and_then(|b| b.requested_intel.as_deref());
            let Some(detail) = trial.describe(receipt, job.opened.reorder, adapter.provider == Some(VideoProvider::Qsv)) else {
                if job.opened.reported_live_probe() {
                    job.helper.reject("live probe contradicts the requested Intel trial");
                }
                return Err(HardwareRefusal::Declined("missing or inconsistent encoder trial receipt".into()));
            };
            job.description.push_str(", ");
            job.description.push_str(&detail);
        }
        if adapter.provider == Some(VideoProvider::MediaFoundation) {
            job.description.push_str(", helper verified D3D11VA NV12 round trip");
            if adapter.mf_b1 {
                job.description.push_str(", host checked four signed probe timestamps and IDR/P/B/IDR headers");
            }
            if adapter.mf_compact {
                job.description.push_str(", four probe inputs with looped black padding and scaled marker readback");
            }
        }
        if adapter.movie_hold {
            job.description.push_str(&format!(", one raw movie input requested for {} matching frames", r.frames));
        }
        let requirement = self.requirement.check(job.uses_hardware_api(), job.on_hardware()).map_err(|why| HardwareRefusal::Declined(why.into()))?;
        job.description.push_str(requirement);
        if adapter.calibration.is_some() {
            job.description.push_str(if self.requirement.allows_fallback() {
                ", automatic selection with installed BD-rate calibration"
            } else {
                ", required installed BD-rate calibration"
            });
        }
        job.description.push_str(earlier);
        job.helper.dedicate_to_export(job.opened.job);
        Ok(Box::new(job))
    }

    fn adapter_plan<'a>(
        &self,
        adapter: &VideoAdapter,
        r: &HardwareRequest,
        by: Instant,
        stop: Option<&'a AtomicBool>,
        launch: nvenc::Launch,
    ) -> Result<AdapterStart<'a>, HardwareRefusal> {
        let (codec, profile) = match (r.codec, r.bit_depth) {
            (HardwareCodec::H264, _) => (Codec::H264, "high"),
            (HardwareCodec::Hevc, 10) => (Codec::Hevc, "main10"),
            (HardwareCodec::Hevc, _) => (Codec::Hevc, "main"),
            (HardwareCodec::Av1, _) => return Err(HardwareRefusal::Declined("the video helper protocol has no AV1".into())),
        };
        if adapter.provider == Some(VideoProvider::MediaFoundation) && (!adapter.probe || r.bit_depth != 8) {
            return Err(HardwareRefusal::Declined("MF requires an 8-bit live probe".into()));
        }
        if adapter.mf_b1 {
            if r.codec != HardwareCodec::H264 || r.keyint < 3 {
                return Err(HardwareRefusal::Declined("MF B trial requires H.264 and a key interval of at least three".into()));
            }
            if std::env::var_os("EFFECTCRAFT_HW_RATE").is_some_and(|v| v != "vbr") || std::env::var_os("EFFECTCRAFT_HW_BFRAMES").is_some_and(|v| v != "1") {
                return Err(HardwareRefusal::Declined("MF B trial conflicts with the requested rate or B-picture setting".into()));
            }
        }
        if adapter.probe {
            if r.quality.is_some() || self.vt_quality_permille.is_some() {
                return Err(HardwareRefusal::Declined("live probe requires bitrate control".into()));
            }
            if !matches!((r.codec, r.bit_depth), (HardwareCodec::H264, 8) | (HardwareCodec::Hevc, 8 | 10)) {
                return Err(HardwareRefusal::Declined("unsupported live probe depth".into()));
            }
            if adapter.provider == Some(VideoProvider::VideoToolbox) {
                let point = serde_json::from_value(serde_json::json!({
                    "codec":codec, "profile":profile, "bit_depth":r.bit_depth, "width":r.width, "height":r.height,
                    "rate":r.rate, "keyint":r.keyint, "fallback_kbps":r.bitrate_kbps, "bitrate_kbps":r.bitrate_kbps
                }))
                .map_err(|_| HardwareRefusal::Declined("invalid VT bitrate probe".into()))?;
                return self.open_calibrated_vt(adapter, &[point], r, by, stop).map(|job| AdapterStart::Done(Box::new(job)));
            }
        }
        if adapter.provider.is_none() && r.bit_depth != 8 {
            return Err(HardwareRefusal::Declined("the unpinned example helper is 8-bit only".into()));
        }
        if adapter.mode.is_some() && adapter.policy == RatePolicy::Intent && r.quality.is_some() {
            return Err(HardwareRefusal::Declined("VBR trials require an explicit bitrate".into()));
        }
        let b1 = adapter.mf_b1 || adapter.mode.as_deref().is_some_and(|mode| mode.starts_with("b1-"));
        if b1 && r.keyint < 3 {
            return Err(HardwareRefusal::Declined("B1 trials require a key interval of at least three".into()));
        }
        if adapter.intel.is_some() && r.quality.is_some() {
            return Err(HardwareRefusal::Declined("low-power trials require an explicit bitrate".into()));
        }
        if let Some(points) = &adapter.vt_points {
            return self.open_calibrated_vt(adapter, points, r, by, stop).map(|job| AdapterStart::Done(Box::new(job)));
        }
        let plan = if adapter.policy != RatePolicy::Plain {
            if self.vt_quality_permille.is_some() {
                return Err(HardwareRefusal::Declined("rate intent conflicts with a raw VT point".into()));
            }
            if adapter.policy == RatePolicy::HeldQp && r.keyint > 240 {
                return Err(HardwareRefusal::Declined("held surface replay supports key intervals up to 240".into()));
            }
            let plan = if matches!(adapter.policy, RatePolicy::FixedQp | RatePolicy::HeldQp) { intent::Plan::fixed(r)? } else { intent::Plan::new(r)? };
            if adapter.provider == Some(VideoProvider::VideoToolbox) {
                return self.open_calibrated_vt(adapter, &[plan.point(r)?], r, by, stop).map(|job| AdapterStart::Done(Box::new(job)));
            }
            Some(plan)
        } else if r.quality.is_some() {
            return Err(HardwareRefusal::Declined("this helper did not negotiate constant quality".into()));
        } else {
            None
        };
        let cqp = plan.and_then(|p| p.cqp);
        let cq = match (adapter.policy, plan) {
            (RatePolicy::NvencTarget, Some(p)) => Some(p.nvenc_target(r)?),
            _ => None,
        };
        if !matches!(launch, nvenc::Launch::Ordinary)
            && (std::env::var_os("EFFECTCRAFT_NVENC_TRIAL").is_some()
                || std::env::var_os("EFFECTCRAFT_HW_RATE").is_some_and(|rate| rate != "vbr")
                || std::env::var_os("EFFECTCRAFT_HW_BFRAMES").is_some_and(|count| count != "0"))
        {
            return Err(HardwareRefusal::Declined("NVENC trial requires VBR without B pictures or a manual NVENC override".into()));
        }
        Ok(AdapterStart::Ready(AdapterPlan { codec, profile, b1, plan, cqp, cq }))
    }

    fn device_skipped(&self, adapter: &VideoAdapter, api: Option<VideoProvider>) -> bool {
        if api == Some(VideoProvider::D3d12Va)
            && (!cfg!(windows) || adapter.provider != api || !(adapter.probe || matches!(adapter.policy, RatePolicy::Intent | RatePolicy::FixedQp)))
        {
            return true;
        }
        if api == Some(VideoProvider::MediaFoundation) && !adapter.probe {
            return true;
        }
        (adapter.provider.is_some() && adapter.provider != api) || (self.vt_quality_permille.is_some() && api != Some(VideoProvider::VideoToolbox))
    }

    fn try_adapter<'a>(
        &self,
        adapter: &VideoAdapter,
        r: &HardwareRequest,
        by: Instant,
        stop: Option<&'a AtomicBool>,
        launch: nvenc::Launch,
    ) -> Result<Job<'a>, HardwareRefusal> {
        use VideoError::{CachedTimeout, CachedUnsupported, DeviceBlocked};

        let selection = match launch {
            nvenc::Launch::Auto(selection) => Some(selection),
            _ => None,
        };

        let ready = match self.adapter_plan(adapter, r, by, stop, launch)? {
            AdapterStart::Done(job) => return Ok(*job),
            AdapterStart::Ready(ready) => ready,
        };
        let AdapterPlan { codec, profile, b1, plan, cqp, cq } = ready;
        let command = adapter_command(adapter, selection, launch, cq, self.vt_quality_permille, profile, r.frames);
        let mut video =
            (adapter.provider == Some(VideoProvider::VideoToolbox) || self.vt_quality_permille.is_some()).then(vt::VideoPermit::acquire).transpose()?;
        let mut helper = if let Some(permit) = &video {
            VideoHelper::start_reserved(command, self.options, by, stop, adapter.provider.is_some(), permit.clone())
        } else if adapter.provider.is_some() {
            VideoHelper::start_adapter(command, self.options, by, stop)
        } else {
            VideoHelper::start_for_export(command, self.options, by.saturating_duration_since(Instant::now()), stop)
        }
        .map_err(|e| adapter.refusal(e))?;
        if adapter.probe && adapter.provider != Some(VideoProvider::MediaFoundation) {
            helper.set_pair_frames(r.frames);
        }
        if let Some(table) = &adapter.calibration {
            helper.require_calibration(table.clone());
        }
        // encode.open addresses only an id. Duplicate ids could combine one
        // device's advertised API with a different device's capabilities.
        let mut ids = HashSet::new();
        if helper.devices().iter().any(|d| d.id.trim().is_empty() || !ids.insert(d.id.as_str())) {
            let why = "the video helper advertised missing or ambiguous device ids";
            helper.reject(why);
            return Err(HardwareRefusal::Declined(why.into()));
        }
        let mut why = HardwareRefusal::Declined("no device advertised the requested API".into());
        for (index, device) in helper.devices().to_vec().into_iter().enumerate() {
            running(stop)?;
            if Instant::now() >= by {
                return Err(HardwareRefusal::Declined("the video helper did not open in time".into()));
            }
            let api = VideoProvider::advertised(&device.api);
            if self.device_skipped(adapter, api) {
                continue;
            }
            // An unpinned helper identifies its engines only in hello.
            if api == Some(VideoProvider::VideoToolbox) && video.is_none() {
                match vt::VideoPermit::acquire() {
                    Ok(permit) => {
                        helper.set_reservation(Some(permit.clone())).map_err(|e| adapter.refusal(e))?;
                        video = Some(permit);
                    }
                    Err(busy) => {
                        why = busy;
                        continue;
                    }
                }
            } else if api != Some(VideoProvider::VideoToolbox) && video.is_some() {
                helper.set_reservation(None).map_err(|e| adapter.refusal(e))?;
                video = None;
            }
            let params = EncodeParams {
                device: device.id,
                codec,
                width: r.width,
                height: r.height,
                rate: r.rate,
                bitrate_kbps: if self.vt_quality_permille.is_some() || cqp.is_some() || cq.is_some() { 0 } else { plan.map_or(r.bitrate_kbps, |p| p.average) },
                vt_quality_permille: self.vt_quality_permille,
                profile: profile.into(),
                keyint: r.keyint,
                colour: Colour { primaries: r.primaries.into(), transfer: r.transfer.into(), matrix: r.matrix.into(), range: ColourRange::Limited },
            };
            let result = match (cqp, cq) {
                (Some(qp), None) => helper.open_cqp_encoder_bounded(&params, qp, MAX_EXCHANGE, |config, samples| r.validate_cqp_probe(config, samples).is_ok()),
                (None, Some(target)) => helper.open_nvenc_cq(&params, target, MAX_EXCHANGE),
                (None, None) => helper.open_encoder_bounded(&params, MAX_EXCHANGE),
                _ => return Err(HardwareRefusal::Declined("conflicting HEVC rate controls".into())),
            };
            if let Err(problem) = &result
                && let Some(control) = selection.and_then(|s| s.retry(problem, helper.is_running()))
            {
                // The bridge serves one job. Release its pipes and exchange
                // before launching the only allowed retry on the same budget.
                drop(helper);
                running(stop)?;
                if Instant::now() >= by {
                    return Err(HardwareRefusal::Declined("no startup time remaining for the NVENC control".into()));
                }
                return self.try_adapter(adapter, r, by, stop, nvenc::Launch::Auto(control));
            }
            let mut opened = match result {
                Ok(opened) => opened,
                Err(VideoError::Job { .. }) if cqp.is_some() && !helper.is_running() => {
                    return Err(HardwareRefusal::Declined("could not verify the fixed-QP receipt and IDR/P/IDR probe".into()));
                }
                Err(e @ (VideoError::Job { .. } | VideoError::Uncalibrated | DeviceBlocked | CachedUnsupported | CachedTimeout)) if helper.is_running() => {
                    why = adapter.refusal(e);
                    continue;
                }
                Err(e) => return Err(adapter.refusal(e)),
            };
            if !opened.hardware
                && let Some(provider) = api
            {
                let reason = if adapter.provider.is_some() {
                    "did not confirm an active hardware session".to_string()
                } else {
                    format!("{} did not confirm an active hardware session", provider.name())
                };
                helper.reject(&reason);
                return Err(HardwareRefusal::Declined(reason));
            }
            if api == Some(VideoProvider::VideoToolbox)
                && (opened.vt_quality_permille.is_some() || adapter.calibration.is_some())
                && !helper.vt_settings_confirmed()
            {
                return Err(HardwareRefusal::Declined("missing live VT rate and timing readback".into()));
            }
            if b1 != opened.b1_requested() {
                return Err(HardwareRefusal::Declined("B1 evidence and requested session differ".into()));
            }
            let mut checked_packets = cqp.map(|_| 3);
            let description = if let Some(provider) = adapter.provider {
                if cqp.is_none()
                    && let Err(reason) = r.validate_configuration(&opened.codec_config, opened.reorder)
                {
                    helper.reject(&reason);
                    return Err(HardwareRefusal::Declined("invalid codec configuration or reorder depth".into()));
                }
                if let Some(mode) = &adapter.mode {
                    let proof = if b1 {
                        let samples = opened
                            .take_b1_probe(provider.name(), &params, r.bit_depth, mode)
                            .ok_or_else(|| HardwareRefusal::Declined("missing or inconsistent B1 VBR evidence".into()))?;
                        r.validate_b1_probe(&opened.codec_config, &samples).map_err(HardwareRefusal::Declined)?;
                        checked_packets = Some(4);
                        "four signed probe timestamps and IDR/P/B/IDR headers checked"
                    } else {
                        if !opened.confirmed_mode(provider.name(), &params, r.bit_depth, mode, cqp) {
                            return Err(HardwareRefusal::Declined("missing or inconsistent live encoder mode receipt".into()));
                        }
                        checked_packets = Some(3);
                        if provider == VideoProvider::Vaapi { "one probe input, three probe packets checked" } else { "three probe packets checked" }
                    };
                    format!("{} (device #{}, {mode} requested, {proof}, bytes may change)", provider.name(), index + 1)
                } else if adapter.probe || adapter.policy == RatePolicy::Intent {
                    let evidence = if adapter.nvenc_tail {
                        opened.confirmed_nvenc_tail(&params, r.bit_depth)
                    } else if adapter.mf_b1 {
                        let samples =
                            opened.take_mf_b1_probe(&params).ok_or_else(|| HardwareRefusal::Declined("missing or inconsistent MF B probe samples".into()))?;
                        r.validate_b1_probe(&opened.codec_config, &samples).map_err(HardwareRefusal::Declined)?;
                        Some(("VBR", 4))
                    } else if adapter.movie_hold && provider == VideoProvider::Vaapi {
                        opened.confirmed_held_vaapi(&params, r.bit_depth, r.frames)
                    } else if adapter.movie_hold {
                        opened.confirmed_held_mf(&params, r.frames)
                    } else if adapter.mf_compact {
                        opened.confirmed_compact_mf(&params)
                    } else {
                        opened.confirmed_probe(provider.name(), &params, r.bit_depth)
                    };
                    let extra_trial = adapter.intel.is_none() && opened.bridge.as_ref().is_some_and(|b| b.requested_intel.is_some());
                    let Some((mode, packets)) = evidence.filter(|_| !extra_trial) else {
                        if opened.reported_live_probe() {
                            helper.reject("live probe contradicts the requested session");
                        }
                        return Err(HardwareRefusal::Declined("missing or inconsistent live probe".into()));
                    };
                    checked_packets = Some(packets);
                    format!(
                        "{} (helper reported forced IDR, {packets} checked packets, device #{}), {profile} {}-bit {}x{} at {}/{}, {mode} request {} kbps, driver controls unverified",
                        provider.name(),
                        index + 1,
                        r.bit_depth,
                        r.width,
                        r.height,
                        r.rate[0],
                        r.rate[1],
                        params.bitrate_kbps
                    )
                } else {
                    if params.bitrate_kbps > 0
                        && let Some(bridge) = &opened.bridge
                        && bridge.confirmed_request(provider.name(), profile, r.bit_depth, params.bitrate_kbps).is_none()
                    {
                        return Err(HardwareRefusal::Declined("inconsistent provider rate receipt".into()));
                    }
                    format!("{} (session reported by helper, device #{})", provider.name(), index + 1)
                }
            } else {
                format!("{} ({}, {}), helper {}", device.api, device.name, device.driver, helper.version())
            };
            let description = if opened.reorder > 0 {
                format!("{description}, decode lead {} frames, output delay up to {} frames", opened.reorder, opened.delay)
            } else {
                description
            };
            if Instant::now() >= by {
                return Err(HardwareRefusal::Declined("the video helper did not open in time".into()));
            }
            let description = describe_rate(description, adapter, r, &ready, api, &opened, &helper)?;
            if Instant::now() >= by {
                return Err(HardwareRefusal::Declined("the video helper did not open in time".into()));
            }
            let mut description = description;
            if let Some(selection) = selection {
                description.push_str(&selection.describe());
            }
            if let nvenc::Launch::Tail(held) = launch {
                description.push_str(&format!(", CUDA end hold requested for {held} frames, {} raw movie inputs planned", r.frames - held + 1));
            }
            let (description, hold) = if adapter.policy == RatePolicy::HeldQp {
                if !opened.surface || !helper.supports_surface_repeat(opened.job) {
                    return Err(HardwareRefusal::Declined("held surface replay requires negotiated semiplanar repeats".into()));
                }
                (format!("{description}, held surface GOP replay enabled"), Some(hold::Hold::new(r.keyint, r.rate[1])))
            } else {
                (description, None)
            };
            let probe = checked_packets.map(|n| EncoderProbe { checked_packets: Some(n), delay_bound_frames: opened.delay, pair_key: helper.pair_key() });
            let amf_qsv = matches!(api, Some(VideoProvider::Amf | VideoProvider::Qsv));
            return Ok(Job {
                helper,
                opened,
                description,
                bit_depth: r.bit_depth,
                quality: r.quality,
                guard: plan.map(intent::Plan::guard),
                probe,
                hold,
                amf_qsv,
                video,
            });
        }
        Err(why)
    }
}

/// Dropping it stops the helper process.
struct Job<'a> {
    helper: VideoHelper<'a>,
    opened: Opened,
    description: String,
    bit_depth: u8,
    quality: Option<u8>,
    guard: Option<intent::Guard>,
    probe: Option<EncoderProbe>,
    hold: Option<hold::Hold>,
    amf_qsv: bool,
    // The helper also retains this permit until its child exits.
    video: Option<std::sync::Arc<vt::VideoPermit>>,
}

fn packets(from: Vec<EncodedPacket>) -> Vec<HardwarePacket> {
    from.into_iter().map(|EncodedPacket { data, pts, dts, key }| HardwarePacket { data, pts, dts, key }).collect()
}

impl HardwareJob for Job<'_> {
    fn encoder_probe(&self) -> Option<EncoderProbe> {
        self.probe
    }

    fn prefers_early_submit(&self) -> bool {
        self.video.is_some()
    }

    fn description(&self) -> String {
        match self.opened.nvenc_observation() {
            Some(observation) => format!("{}, {observation}, quality unverified", self.description),
            None => self.description.clone(),
        }
    }
    fn backpressure(&self) -> Option<&str> {
        self.helper.backpressure(self.opened.job)
    }
    fn on_hardware(&self) -> bool {
        self.opened.hardware && self.opened.bridge.is_none()
    }
    fn uses_hardware_api(&self) -> bool {
        self.opened.hardware
    }
    fn no_input_dispatched(&self) -> bool {
        self.helper.no_input_dispatched(self.opened.job)
    }
    fn quality_point(&self) -> Option<(&'static str, u16)> {
        self.opened.vt_quality_permille.map(|q| ("VT quality", q))
    }
    fn bit_depth(&self) -> u8 {
        self.bit_depth
    }
    fn quality_intent(&self) -> Option<u8> {
        self.quality
    }
    fn b1_vbr(&self) -> bool {
        self.opened.b1_requested()
    }
    fn fixed_luma_qp(&self) -> Option<u8> {
        self.guard.as_ref()?.fixed_luma_qp()
    }
    fn accepts_surface(&self) -> bool {
        self.opened.surface
    }
    fn prefers_surface_reuse(&self) -> bool {
        (self.video.is_some() || self.opened.held_mf_surface() || (self.amf_qsv && self.hold.is_none()))
            && self.opened.surface
            && self.helper.supports_surface_repeat(self.opened.job)
    }
    fn prefers_borrowed_patches(&self) -> bool {
        self.amf_qsv && self.hold.is_none() && self.helper.supports_surface_patch(self.opened.job) && std::env::var_os("EFFECTCRAFT_AMF_QSV_PATCH").is_none()
    }
    fn retains_last_planar(&self) -> bool {
        self.amf_qsv && self.hold.is_none() && self.helper.supports_planar_repeat(self.opened.job)
    }
    fn repeat_planar(&mut self, source: u64) -> Result<bool, ExportError> {
        if !self.retains_last_planar() {
            return Ok(false);
        }
        self.helper.repeat_planar(self.opened.job, source).map_err(failure)
    }
    fn accepts_surface_changes(&self) -> bool {
        self.hold.is_none() && self.helper.supports_surface_patch(self.opened.job) && std::env::var("EFFECTCRAFT_AMF_QSV_PATCH").is_ok_and(|v| v == "1")
    }
    fn submit_surface_changes(&mut self, previous: u64, prior: &[u8], bytes: &[u8]) -> Result<Option<u64>, ExportError> {
        if self.hold.is_some() {
            return Ok(None);
        }
        self.helper.submit_surface_changes(self.opened.job, previous, prior, bytes).map_err(failure)
    }
    fn replayed_surfaces(&self) -> Option<u64> {
        self.hold.as_ref().map(hold::Hold::replayed)
    }
    fn submit_surface(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.helper.submit_surface(self.opened.job, bytes).map_err(failure)?;
        if let Some(hold) = &mut self.hold {
            hold.uploaded(true)?;
        }
        Ok(())
    }
    fn repeat_surface(&mut self) -> Result<bool, ExportError> {
        if let Some(hold) = &mut self.hold
            && hold.repeat()?
        {
            return Ok(true);
        }
        let accepted = self.helper.repeat_surface(self.opened.job).map_err(failure)?;
        if accepted && let Some(hold) = &mut self.hold {
            hold.submitted()?;
        }
        Ok(accepted)
    }
    fn submit10(&mut self, y: &[u16], u: &[u16], v: &[u16]) -> Result<(), ExportError> {
        self.helper.submit10(self.opened.job, y, u, v).map_err(failure)?;
        if let Some(hold) = &mut self.hold {
            hold.uploaded(false)?;
        }
        Ok(())
    }
    fn codec_config(&self) -> &[u8] {
        &self.opened.codec_config
    }
    fn reorder(&self) -> u32 {
        self.opened.reorder
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<(), ExportError> {
        self.helper.submit(self.opened.job, &Picture { y, u, v }).map_err(failure)?;
        if let Some(hold) = &mut self.hold {
            hold.uploaded(false)?;
        }
        Ok(())
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        let batch = if let Some(hold) = &mut self.hold {
            if let Some(packet) = hold.take_ready() { vec![packet] } else { hold.receive(self.helper.take_packets(self.opened.job).map_err(failure)?, false)? }
        } else {
            self.helper.take_packets(self.opened.job).map_err(failure)?
        };
        if let Some(guard) = &mut self.guard {
            guard.observe(&batch, false)?;
        }
        Ok(packets(batch))
    }
    fn finish(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        let batch = if let Some(hold) = &mut self.hold {
            // Pick up any replies already waiting during a long hold before
            // asking the helper to wait for the remaining frame deadlines.
            let mut batch = self.helper.take_packets(self.opened.job).map_err(failure)?;
            batch.extend(self.helper.finish(self.opened.job).map_err(failure)?);
            hold.receive(batch, true)?
        } else {
            self.helper.finish(self.opened.job).map_err(failure)?
        };
        if let Some(guard) = &mut self.guard {
            guard.observe(&batch, true)?;
        }
        Ok(packets(batch))
    }
    fn reject(&mut self, why: &str) {
        self.helper.reject(why);
    }
}

/// [`FileExporter`] with H.264, HEVC and AV1 through `hardware` where it takes the whole request.
pub struct HardwareExporter {
    automatic: bool,
    files: FileExporter,
    hardware: VideoHelperEncoder,
}

impl HardwareExporter {
    // Both normal and mirrored exports negotiate through the same
    // calibrated provider. Never open a new session for a copy.
    fn movie_policy(&self) -> Option<bool> {
        #[cfg(target_os = "linux")]
        let auto_screen = self.hardware.adapters.iter().any(|a| a.software.as_ref().is_some_and(|s| s.auto_screen));
        #[cfg(not(target_os = "linux"))]
        let auto_screen = false;
        (auto_screen || self.hardware.adapters.iter().any(|adapter| adapter.nvenc_auto)).then_some(auto_screen)
    }

    /// Require a named live hardware API probe. A bridge may lack independent
    /// confirmation of physical execution, which stays visible in the log.
    pub fn required(mut hardware: VideoHelperEncoder) -> Result<Self, String> {
        if hardware.adapters.is_empty() || hardware.adapters.iter().any(|a| !a.probe || a.provider.is_none()) {
            return Err("hardware encoding requires a named live probe adapter".into());
        }
        hardware.requirement = Requirement::Api;
        hardware.fallback_history = false;
        Ok(Self::new(hardware))
    }

    /// Forced Hardware also needs the encoder's session readback. A bridge
    /// that can only prove which API it requested may still run in API mode.
    pub fn confirmed(hardware: VideoHelperEncoder) -> Result<Self, String> {
        let mut exporter = Self::required(hardware)?;
        exporter.hardware.requirement = Requirement::Session;
        Ok(exporter)
    }

    pub fn new(hardware: VideoHelperEncoder) -> Self {
        Self { files: FileExporter::default(), hardware, automatic: false }
    }
}

impl Exporter for HardwareExporter {
    fn formats(&self) -> Vec<OutputFormat> {
        self.files.formats()
    }
    fn supports_skip_existing(&self, settings: &effectcraft_project::render_queue::RenderSettings) -> bool {
        self.files.supports_skip_existing(settings)
    }
    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        effectcraft_engine::render::passes::block_on(self.export_async(job, progress))
    }
    fn export_fanout(
        &self,
        job: &ExportJob,
        followers: &[effectcraft_engine::render_queue::PlannedOutput],
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Option<Result<(ExportResult, Vec<effectcraft_engine::render_queue::Publication>), String>> {
        if !self.automatic {
            return None;
        }
        if !matches!(job.item.output.format, OutputFormat::H264 | OutputFormat::Hevc) {
            return self.files.export_fanout(job, followers, progress);
        }
        if job.staged_timeline {
            return None;
        }
        if self.hardware.prefer_complete_history()
            && let Some(reason) = automatic::unavailable(&self.hardware.adapters, job)
        {
            let result = self.files.export_fanout(job, followers, progress)?;
            return Some(result.map(|(mut leader, copies)| {
                if let Some(timing) = &mut leader.timing {
                    timing.encoder.push_str(&format!(", automatic hardware unavailable ({reason})"));
                }
                (leader, copies)
            }));
        }
        let Some(auto_screen) = self.movie_policy() else {
            return self.files.fanout_with(job, followers, Some(&self.hardware), progress);
        };
        let movie = nvenc::Movie::new(&self.hardware, job, auto_screen);
        self.files.fanout_with(job, followers, Some(&movie), progress)
    }
    fn export_async<'a>(&'a self, job: &'a ExportJob<'a>, progress: &'a mut dyn FnMut(u64, u64) -> bool) -> LocalFuture<'a, Result<ExportResult, String>> {
        if self.hardware.requires_hardware_api() && (job.staged_timeline || !matches!(job.item.output.format, OutputFormat::H264 | OutputFormat::Hevc)) {
            return Box::pin(async { Err("hardware encoding requires a final H.264 or HEVC movie".into()) });
        }
        // Automatic selection must not replace an explicit request for
        // independent groups with a continuous hardware rate history.
        if self.automatic
            && (job.staged_timeline
                || !matches!(job.item.output.format, OutputFormat::H264 | OutputFormat::Hevc)
                || std::env::var_os("EFFECTCRAFT_TESSERA_EVEN_GROUPS").is_some_and(|value| value == "1"))
        {
            return self.files.export_async(job, progress);
        }
        if self.automatic
            && self.hardware.prefer_complete_history()
            && let Some(reason) = automatic::unavailable(&self.hardware.adapters, job)
        {
            return Box::pin(async move {
                log::info!("automatic hardware unavailable ({reason})");
                let mut result = self.files.export_async(job, progress).await?;
                if let Some(timing) = &mut result.timing {
                    timing.encoder.push_str(&format!(", automatic hardware unavailable ({reason})"));
                }
                Ok(result)
            });
        }
        let Some(auto_screen) = self.movie_policy() else {
            return self.files.export_with(job, None, Some(&self.hardware), progress);
        };
        Box::pin(async move {
            let movie = nvenc::Movie::new(&self.hardware, job, auto_screen);
            self.files.export_with(job, None, Some(&movie), progress).await
        })
    }
}

#[test]
fn d3d12_requires_windows_and_a_checked_rate_path() {
    let path = std::env::current_exe().unwrap();
    let adapter = |name: &str| format!("{name}={}", path.display()).parse::<VideoAdapter>();
    for name in ["d3d12va", "d3d12va-lp4", "d3d12va-b1-default-vbr", "d3d12va-cq"] {
        assert!(adapter(name).is_err());
    }
    for name in ["d3d12va-probe", "d3d12va-intent", "d3d12va-cqp"] {
        assert_eq!(adapter(name).is_ok(), cfg!(windows));
    }
}

#[test]
fn intel_trials_need_a_supported_api_and_explicit_bitrate() {
    let path = std::env::current_exe().unwrap();
    let adapter = |name: &str| format!("{name}={}", path.display()).parse::<VideoAdapter>();
    for bad in ["qsv-lp0", "vaapi-std8", "nvenc-lp4", "amf-std1", "vt-lp2", "qsv-lp4-intent"] {
        assert!(adapter(bad).is_err());
    }
    let r = HardwareRequest {
        codec: HardwareCodec::Hevc,
        bit_depth: 10,
        quality: Some(70),
        frames: 30,
        width: 1920,
        height: 1080,
        rate: [30, 1],
        bitrate_kbps: 8000,
        keyint: 30,
        primaries: 1,
        transfer: 1,
        matrix: 1,
    };
    for name in ["qsv-lp7", "vaapi-std4"] {
        let mut trial = adapter(name).unwrap();
        trial.command = Box::new(|| panic!("a quality request must decline before starting the helper"));
        let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
        assert!(matches!(encoder.open(&r, None), Err(HardwareRefusal::Declined(why)) if why.contains("explicit bitrate")));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn vaapi_hold_requires_a_static_hint_before_launch_and_refuses_incompatible_profiles_first() {
    let path = std::env::current_exe().unwrap();
    let mut trial = format!("vaapi-hold-probe={}", path.display()).parse::<VideoAdapter>().unwrap();
    trial.command = Box::new(|| panic!("unverified hold must never start a provider"));
    let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
    let base = HardwareRequest {
        codec: HardwareCodec::Hevc,
        bit_depth: 10,
        quality: None,
        frames: 120,
        width: 3840,
        height: 2160,
        rate: [30000, 1001],
        bitrate_kbps: 12000,
        keyint: 60,
        primaries: 1,
        transfer: 1,
        matrix: 1,
    };
    for request in [
        HardwareRequest { frames: 1, ..base },
        HardwareRequest { frames: 601, ..base },
        HardwareRequest { codec: HardwareCodec::H264, ..base },
        HardwareRequest { quality: Some(80), ..base },
    ] {
        let result = encoder.open_with_hold_hint(&request, None, &|_| panic!("ineligible profile scanned the timeline"));
        assert!(matches!(result, Err(HardwareRefusal::Declined(_))));
    }
    for request in [base, HardwareRequest { codec: HardwareCodec::H264, bit_depth: 8, ..base }] {
        let result = encoder.open_with_hold_hint(&request, None, &|_| false);
        assert!(matches!(result, Err(HardwareRefusal::Declined(reason)) if reason.contains("one static CPU picture")));
    }
}

#[test]
fn tuned_sessions_decline_incompatible_rate_or_format_before_launch() {
    let path = std::env::current_exe().unwrap();
    let adapter = |name: &str| format!("{name}={}", path.display()).parse::<VideoAdapter>();
    for bad in ["qsv-speed-vbr", "qsv-lp0-cqp", "vaapi-lp4-cqp", "amf-lp7-vbr", "amf-quality-cbr", "amf-speed-cqp-vbr", "nvenc-speed-cqp"] {
        assert!(adapter(bad).is_err(), "{bad}");
    }
    let base = HardwareRequest {
        codec: HardwareCodec::Hevc,
        bit_depth: 10,
        quality: Some(70),
        frames: 300,
        width: 3840,
        height: 2160,
        rate: [30, 1],
        bitrate_kbps: 12000,
        keyint: 60,
        primaries: 1,
        transfer: 1,
        matrix: 1,
    };
    for bad in [
        "nvenc-b1-speed-vbr",
        "nvenc-b1-default-cqp",
        "nvenc-default-vbr",
        "qsv-b1-lp7-cqp",
        "amf-b1-speed-cqp",
        "amf-clone-b1-speed-vbr",
        "qsv-b1-hold-lp7-vbr",
    ] {
        assert!(adapter(bad).is_err(), "{bad}");
    }
    for name in ["nvenc-b1-default-vbr", "qsv-b1-lp7-vbr", "amf-b1-speed-vbr"] {
        for request in [base, HardwareRequest { keyint: 2, quality: None, ..base }] {
            let mut trial = adapter(name).unwrap();
            trial.command = Box::new(|| panic!("ineligible B1 trial started a helper"));
            let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
            assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(_))));
        }
    }
    for bad in ["qsv-hold-lp7-vbr", "amf-hold-speed-vbr", "qsv-hold-clone-lp7-cqp", "amf-clone-hold-speed-cqp"] {
        assert!(adapter(bad).is_err(), "{bad}");
    }
    for name in ["qsv-hold-lp7-cqp", "amf-hold-speed-cqp"] {
        for request in [HardwareRequest { keyint: 241, ..base }, HardwareRequest { quality: None, ..base }] {
            let mut trial = adapter(name).unwrap();
            trial.command = Box::new(|| panic!("ineligible replay started a helper"));
            let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
            assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(_))));
        }
    }
    for request in [base, HardwareRequest { quality: None, keyint: 6, ..base }] {
        let mut trial = adapter("nvenc-auto").unwrap();
        trial.command = Box::new(|| panic!("ineligible scene tuning started a helper"));
        let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
        assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(_))));
    }
    for request in
        [HardwareRequest { quality: None, ..base }, HardwareRequest { keyint: 1, ..base }, HardwareRequest { codec: HardwareCodec::H264, bit_depth: 8, ..base }]
    {
        let mut trial = adapter("nvenc-cq").unwrap();
        trial.command = Box::new(|| panic!("ineligible target quality started a helper"));
        let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
        assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(_))));
    }
    for preset in [
        "qsv-lp7",
        "qsv-std1",
        "amf-speed",
        "amf-balanced",
        "amf-quality",
        "qsv-clone-lp7",
        "amf-clone-speed",
        #[cfg(target_os = "linux")]
        "vaapi-surface-lp4",
        #[cfg(target_os = "linux")]
        "vaapi-surface-std7",
    ] {
        for (mode, request) in [
            ("vbr", base),
            ("cqp", HardwareRequest { quality: None, ..base }),
            ("cqp", HardwareRequest { keyint: 1, ..base }),
            ("cqp", HardwareRequest { codec: HardwareCodec::H264, bit_depth: 8, ..base }),
        ] {
            let mut trial = adapter(&format!("{preset}-{mode}")).unwrap();
            trial.command = Box::new(|| panic!("ineligible mode started a helper"));
            let encoder = VideoHelperEncoder::from_adapters(vec![trial]).unwrap();
            assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(_))));
        }
    }
}

#[test]
fn device_only_input_never_opens_a_byte_exchange() {
    let mut encoder = VideoHelperEncoder::new(|| panic!("a host-byte helper must not launch"));
    encoder.require_device_surface = true;
    for bit_depth in [8, 10] {
        let request = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth,
            quality: None,
            frames: 120,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 12000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        assert!(matches!(encoder.open(&request, None), Err(HardwareRefusal::Declined(reason)) if reason.contains("host bytes")));
    }
}
