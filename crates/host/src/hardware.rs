//! Exports through a hardware video helper (`docs/video-helper-protocol.md`).
//!
//! **Not used by EffectCraft.** There is no helper program yet, and no setting, environment
//! variable, command or project turns this on: [`crate::session`] exports with
//! [`crate::FileExporter`]. Tests and the `hardware_export` example build a [`HardwareExporter`]
//! themselves and name the program it runs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::render_queue::LocalFuture;
use effectcraft_engine::{ExportJob, ExportResult, Exporter};
use effectcraft_export::{ExportError, HardwareCodec, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, HardwareVideo};
use effectcraft_helper_host::video::client::{EncodeParams, EncodedPacket, Opened, Options, Picture, VideoError, VideoHelper};
use effectcraft_helper_host::video::wire::{Codec, Colour, ColourRange, ErrorCode};

use crate::FileExporter;

/// The most an export's exchange file may take: two pictures with room for their packets, and the
/// packets of the frames the encoder holds back.
const MAX_EXCHANGE: u64 = 256 << 20;

/// Where the installed video helper lives, relative to the executable's
/// folder: `Contents/Helpers` in a macOS bundle (the executable is in
/// `Contents/MacOS`), `helpers/` beside it elsewhere. Never `PATH`, the
/// current folder, or a settings folder (`docs/video-helper-protocol.md`).
/// `None` when no helper is installed there; the built-in encoder then
/// runs and the render log says why. Discovery only: starting the helper
/// still needs the user's consent and a setting that reaches this hook,
/// neither of which exists yet.
pub fn installed_helper_path(exe_dir: &Path) -> Option<PathBuf> {
    let relative = if cfg!(target_os = "macos") {
        Path::new("../Helpers/effectcraft-helper-video")
    } else if cfg!(target_os = "windows") {
        Path::new("helpers/effectcraft-helper-video.exe")
    } else {
        Path::new("helpers/effectcraft-helper-video")
    };
    let path = exe_dir.join(relative);
    path.is_file().then_some(path)
}

/// A [`VideoHelperEncoder`] for the installed helper, if there is one.
pub fn installed_video_helper(exe_dir: &Path) -> Option<VideoHelperEncoder> {
    let program = installed_helper_path(exe_dir)?;
    Some(VideoHelperEncoder::new(move || {
        let mut c = Command::new(&program);
        c.arg("--effectcraft-helper");
        c
    }))
}

/// Runs one helper process per export.
pub struct VideoHelperEncoder {
    command: Box<dyn Fn() -> Command + Send + Sync>,
    pub options: Options,
    /// What starting the helper and opening the encoder may take together.
    pub start_timeout: Duration,
}

impl VideoHelperEncoder {
    pub fn new(command: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        let load_timeout = Duration::from_secs(60);
        Self { command: Box::new(command), options: Options { load_timeout, ..Options::default() }, start_timeout: Duration::from_secs(30) }
    }
}

fn refusal(e: VideoError) -> HardwareRefusal {
    match e {
        VideoError::Stopped => HardwareRefusal::Stopped,
        other => HardwareRefusal::Declined(other.to_string()),
    }
}

fn failure(e: VideoError) -> ExportError {
    match e {
        VideoError::Stopped => ExportError::Cancelled,
        other => ExportError::Encode(format!("hardware encoding failed: {other}")),
    }
}

impl HardwareVideo for VideoHelperEncoder {
    fn open<'a>(&'a self, r: &HardwareRequest, stop: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        let mut helper = VideoHelper::start_for_export((self.command)(), self.options, self.start_timeout, stop).map_err(refusal)?;
        let mut why = "the video helper found no hardware encoder".to_string();
        for device in helper.devices().to_vec() {
            let (codec, profile) = match r.codec {
                HardwareCodec::H264 => (Codec::H264, "high"),
                HardwareCodec::Hevc => (Codec::Hevc, "main"),
            };
            let params = EncodeParams {
                device: device.id,
                codec,
                width: r.width,
                height: r.height,
                rate: r.rate,
                bitrate_kbps: r.bitrate_kbps,
                profile: profile.into(),
                keyint: r.keyint,
                colour: Colour { primaries: r.primaries.into(), transfer: r.transfer.into(), matrix: r.matrix.into(), range: ColourRange::Limited },
            };
            match helper.open_encoder_bounded(&params, MAX_EXCHANGE) {
                Ok(opened) => {
                    let description = format!("{} ({}, {}), helper {}", device.api, device.name, device.driver, helper.version());
                    return Ok(Box::new(Job { helper, opened, description }));
                }
                // (the next device may take it)
                Err(VideoError::Job { code: ErrorCode::Unsupported, message }) => why = message,
                Err(other) => return Err(refusal(other)),
            }
        }
        Err(HardwareRefusal::Declined(why))
    }
}

/// Dropping it stops the helper process.
struct Job<'a> {
    helper: VideoHelper<'a>,
    opened: Opened,
    description: String,
}

fn packets(from: Vec<EncodedPacket>) -> Vec<HardwarePacket> {
    from.into_iter().map(|EncodedPacket { data, pts, dts, key }| HardwarePacket { data, pts, dts, key }).collect()
}

impl HardwareJob for Job<'_> {
    fn description(&self) -> String {
        self.description.clone()
    }
    fn on_hardware(&self) -> bool {
        self.opened.hardware
    }
    fn codec_config(&self) -> &[u8] {
        &self.opened.codec_config
    }
    fn reorder(&self) -> u32 {
        self.opened.reorder
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<(), ExportError> {
        self.helper.submit(self.opened.job, &Picture { y, u, v }).map_err(failure)
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.helper.take_packets(self.opened.job).map(packets).map_err(failure)
    }
    fn finish(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.helper.finish(self.opened.job).map(packets).map_err(failure)
    }
    fn reject(&mut self, why: &str) {
        self.helper.reject(why);
    }
}

/// [`FileExporter`] with H.264 and HEVC through `hardware` where it takes the whole request.
pub struct HardwareExporter {
    files: FileExporter,
    hardware: VideoHelperEncoder,
}

impl HardwareExporter {
    pub fn new(hardware: VideoHelperEncoder) -> Self {
        Self { files: FileExporter::default(), hardware }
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
    fn export_async<'a>(&'a self, job: &'a ExportJob<'a>, progress: &'a mut dyn FnMut(u64, u64) -> bool) -> LocalFuture<'a, Result<ExportResult, String>> {
        self.files.export_with(job, None, Some(&self.hardware), progress)
    }
}
