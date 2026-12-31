//! AV1 and HEVC through an installed FFmpeg, SVT-AV1, libaom or Kvazaar encoder.
//!
//! The CLI paths use fixed encoder commands ([`effectcraft_software`]). Nothing is
//! bundled or downloaded. A short trial on the same settings runs before the export's first
//! frame: it shows that this build takes them, gives the codec configuration, and checks where the
//! key frames land, so a program that does not fit leaves the built-in encoder to do the work.

//! The explicitly pinned shared-memory helpers instead provide a
//! sequence header at open, before receiving real pictures.

mod aom_loop;
pub mod dmabuf;
mod holds;
mod kvazaar;
pub(super) mod link;
mod packed;
pub(super) mod reordered;
mod screen;
mod svt;

pub(super) use screen::graphics;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use effectcraft_export::{ExportError, HardwareCodec, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, HevcOrder, SharedI420};
use effectcraft_software::{HevcParallelism, I420, InputPicture, InputView, Install, Packet, Provider, Request};
use sha2::{Digest, Sha256};

const POLL: Duration = Duration::from_millis(20);
/// The key frame distance of the trial: short, so that the trial reaches the second key frame.
const TRIAL_KEYINT: u32 = 8;

/// One explicitly named encoder program.
pub(super) struct Software {
    provider: Provider,
    shared: Option<svt::Preset>,
    loop_seed: bool,
    scene_grain: bool,
    pub(super) auto_screen: bool,
    holds: bool,
    program: PathBuf,
    /// The program must have this SHA-256. Without one the export states what it ran.
    pin: Option<[u8; 32]>,
}

fn hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// `sha256:` and 64 hex digits.
fn pin(text: &str) -> Result<[u8; 32], String> {
    let wrong = || "expected sha256: and 64 hex digits after @".to_string();
    let digits = text.strip_prefix("sha256:").filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(wrong)?;
    let mut out = [0; 32];
    for (byte, pair) in out.iter_mut().zip(digits.as_bytes().chunks(2)) {
        *byte = std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok()).ok_or_else(wrong)?;
    }
    Ok(out)
}

impl Software {
    /// Experimental recipes require an explicit program pin.
    pub fn parse(api: &str, program: &str) -> Option<Result<Self, String>> {
        let (name, digest) = api.split_once('@').map_or((api, None), |(name, digest)| (name, Some(digest)));
        let name = name.to_ascii_lowercase();
        let shared = svt::Preset::parse(&name);
        let ffmpeg = matches!(name.as_str(), "ffmpeg-aom-rt8" | "ffmpeg-shm-rt8" | "ffmpeg-shm-rt8-hold" | "ffmpeg-x265" | "ffmpeg-x265-10");
        if ffmpeg && digest.is_none() {
            return Some(Err("the FFmpeg helper requires @sha256:HEX".into()));
        }
        let auto_screen = name == "aom-av1-rt10-auto";
        let loop_seed = matches!(name.as_str(), "aom-av1-rt10-loop" | "kvazaar-screen-loop");
        if loop_seed && digest.is_none() {
            return Some(Err("the experimental loop helper requires @sha256:HEX".into()));
        }
        if name == "svt-av1-offline" && digest.is_none() {
            return Some(Err("offline SVT requires @sha256:HEX".into()));
        }
        let scene_grain = name == "svt-av1-scene-grain";
        if (shared.is_some() || scene_grain || matches!(name.as_str(), "svt-av1-grain8" | "svt-av1-scene")) && digest.is_none() {
            return Some(Err("the experimental SVT helper requires @sha256:HEX".into()));
        }
        if name == "kvazaar-screen" && digest.is_none() {
            return Some(Err("the experimental screen HEVC helper requires @sha256:HEX".into()));
        }
        if name == "aom-av1-luma-grain" && digest.is_none() {
            return Some(Err("the experimental luma grain helper requires @sha256:HEX".into()));
        }
        let holds = name == "kvazaar-holds";
        if (name == "kvazaar-intra" || holds) && digest.is_none() {
            return Some(Err("the experimental all-intra HEVC helper requires @sha256:HEX".into()));
        }
        let provider = match name.as_str() {
            _ if name.starts_with("aom-av1-sr") => {
                let Some(denom) = (9..=16).find(|d| name == format!("aom-av1-sr{d}")) else {
                    return Some(Err("expected aom-av1-sr9 through aom-av1-sr16".into()));
                };
                if digest.is_none() {
                    return Some(Err("the experimental AV1 super-resolution helper requires @sha256:HEX".into()));
                }
                Provider::AomAv1Superres(denom)
            }
            "ffmpeg-aom-rt8" | "ffmpeg-shm-rt8" | "ffmpeg-shm-rt8-hold" => Provider::FfmpegAomRealtime8,
            "ffmpeg-x265" => Provider::FfmpegX265Nv12,
            "ffmpeg-x265-10" => Provider::FfmpegX265P010,
            // Share the existing SVT input validation. Only the CLI uses its argv.
            _ if shared.is_some() => Provider::SvtAv1P10,
            "svt-av1" => Provider::SvtAv1P10,
            // Unresolved until request_with_budget receives the quality.
            "svt-av1-offline" => Provider::SvtAv1Offline(0),
            "svt-av1-scene" => Provider::SvtAv1P10Screen,
            // Prove grain signalling on a synthetic trial at level 8. The
            // scene recipe must reselect its live level from actual input.
            "svt-av1-grain8" | "svt-av1-scene-grain" => Provider::SvtAv1P10Grain8,
            "aom-av1" => Provider::AomAv1Realtime8,
            "aom-av1-luma-grain" => Provider::AomAv1LumaGrain,
            "aom-av1-rt10" | "aom-av1-rt10-loop" | "aom-av1-rt10-auto" => Provider::AomAv1Realtime10,
            "aom-av1-good6" => Provider::AomAv1Good6,
            "aom-av1-rt8-screen" => Provider::AomAv1Realtime8Screen,
            "aom-av1-rt10-screen" => Provider::AomAv1Realtime10Screen,
            "aom-av1-good6-screen" => Provider::AomAv1Good6Screen,
            "kvazaar" => Provider::KvazaarHevcFast,
            "kvazaar-screen" | "kvazaar-screen-loop" => Provider::KvazaarHevcScreen,
            "kvazaar-intra" | "kvazaar-holds" => Provider::KvazaarHevcIntra,
            "kvazaar-wpp" => Provider::KvazaarHevcWpp,
            "kvazaar-tiles" => Provider::KvazaarHevcTiles,
            "kvazaar-b8" => Provider::KvazaarHevcB8,
            _ => return None,
        };
        let screen = matches!(provider, Provider::AomAv1Realtime8Screen | Provider::AomAv1Realtime10Screen | Provider::AomAv1Good6Screen);
        if (screen || auto_screen) && digest.is_none() {
            return Some(Err("the experimental libaom screen helper requires @sha256:HEX".into()));
        }
        // Explicit operator choice only. Resolve relative to the installed
        // CLI, never PATH, a project, the working directory or an environment variable.
        let program = if program == "installed" {
            if digest.is_none() {
                return Some(Err("an installed software helper requires @sha256:HEX".into()));
            }
            let binary = match shared {
                Some(svt::Preset::Ffmpeg | svt::Preset::FfmpegHold) => effectcraft_software::FFMPEG_SIDECAR,
                Some(_) => effectcraft_software::SVT_SIDECAR,
                None => provider.executable_name(),
            };
            let Ok(mut path) = std::env::current_exe() else {
                return Some(Err("cannot locate the installed CLI".into()));
            };
            path.pop();
            path.join("helpers").join(binary)
        } else {
            PathBuf::from(program)
        };
        if !program.is_absolute() {
            return Some(Err("a software encoder needs an absolute executable path".into()));
        }
        Some(digest.map(pin).transpose().map(|pin| Self { provider, program, pin, shared, loop_seed, scene_grain, auto_screen, holds }))
    }

    pub(super) fn fixed_denom(&self) -> Option<u8> {
        self.provider.superres_denom()
    }

    pub fn name(&self) -> &'static str {
        if matches!(self.shared, Some(svt::Preset::FfmpegHold)) {
            return "FFmpeg libaom shared input static group replay";
        }
        if matches!(self.shared, Some(svt::Preset::Ffmpeg)) {
            return "FFmpeg libaom shared input";
        }
        if matches!(self.shared, Some(svt::Preset::P8Card)) {
            return "SVT-AV1 static card replay";
        }
        if matches!(self.shared, Some(svt::Preset::P8Hold)) {
            return "SVT-AV1 static group replay";
        }
        if self.shared.is_some() {
            return "SVT-AV1 shared input";
        }
        if self.scene_grain {
            return "SVT-AV1 P10 (experimental scene grain, level 8 trial, first-picture denoise estimate, changes pixels)";
        }
        if self.loop_seed && self.provider == Provider::KvazaarHevcScreen {
            return "Kvazaar (experimental screen loop, bitrate history may restart, bytes may change)";
        }
        if self.loop_seed {
            return "libaom (experimental realtime 10 loop, bitrate history may restart, bytes may change)";
        }
        if self.auto_screen {
            return "libaom (realtime 10 automatic content tune)";
        }
        match self.provider {
            Provider::SvtAv1P10 => "SVT-AV1",
            Provider::SvtAv1Tier { .. } => "SVT-AV1 offline (experimental tiered random access, changes pixels)",
            Provider::SvtAv1Offline(_) => "SVT-AV1 offline (experimental P10 random access, changes pixels)",
            Provider::SvtAv1P10Screen => "SVT-AV1 P10 (experimental scene selection)",
            Provider::SvtAv1P10Grain8 => "SVT-AV1 P10 (experimental denoise + film grain 8 requested, changes pixels)",
            Provider::SvtAv1SceneGrain(_) => "SVT-AV1 P10 (experimental scene grain, changes pixels)",
            Provider::FfmpegX265Nv12 => "FFmpeg libx265 (ffmpeg-x265, NV12, ultrafast low delay requested)",
            Provider::FfmpegX265P010 => "FFmpeg libx265 (ffmpeg-x265-10, P010LE, ultrafast low delay requested)",
            Provider::FfmpegAomRealtime8 => "FFmpeg libaom (ffmpeg-aom-rt8, realtime 8 requested)",
            Provider::AomAv1Realtime8 => "libaom (realtime 8 requested)",
            Provider::AomAv1LumaGrain => "libaom (realtime 8, experimental added luma grain requested, changes pixels)",
            Provider::AomAv1Realtime10 => "libaom (realtime 10 requested)",
            Provider::AomAv1Good6 => "libaom (good 6 requested)",
            Provider::AomAv1Realtime8Screen => "libaom (realtime 8 screen, palette and intra-block copy requested)",
            Provider::AomAv1Realtime10Screen => "libaom (realtime 10 screen, palette and intra-block copy requested)",
            Provider::AomAv1Good6Screen => "libaom (good 6 screen, palette and intra-block copy requested)",
            Provider::AomAv1Superres(_) => "libaom (experimental good 6, fixed horizontal super-resolution, changes pixels)",
            Provider::KvazaarHevcFast => "Kvazaar",
            Provider::KvazaarHevcScreen => "Kvazaar (experimental screen, transform skip requested, integer motion search)",
            Provider::KvazaarHevcIntra if self.holds => "Kvazaar (experimental held IDRs, output bytes may change)",
            Provider::KvazaarHevcIntra | Provider::KvazaarHevcFixed(_) => "Kvazaar (experimental ultrafast all-intra, output bytes may change)",
            Provider::KvazaarHevcWpp => "Kvazaar (wavefront)",
            Provider::KvazaarHevcTiles => "Kvazaar (tiles)",
            Provider::KvazaarHevcB8 => "Kvazaar (closed B groups)",
        }
    }

    fn request(&self, r: &HardwareRequest) -> Result<Request, String> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16) as u32;
        self.request_with_budget(r, threads)
    }

    fn request_with_budget(&self, r: &HardwareRequest, threads: u32) -> Result<Request, String> {
        let codec = if self.provider.is_hevc() { HardwareCodec::Hevc } else { HardwareCodec::Av1 };
        if r.codec != codec {
            return Err("does not make this format".into());
        }
        let depth = self.provider.surface_depth().unwrap_or(8);
        if r.bit_depth != depth {
            return Err(format!("takes {depth}-bit pictures only"));
        }
        let offline = matches!(self.provider, Provider::SvtAv1Offline(_));
        let provider = if offline {
            r.reordered_av1_trial()?;
            Provider::SvtAv1Offline(r.offline_av1_crf().ok_or("offline SVT needs an 8-bit AV1 quality request")?)
        } else if self.holds {
            Provider::KvazaarHevcFixed(r.hevc_cqp().ok_or("held HEVC needs a quality request")?)
        } else if r.quality.is_some() {
            return Err("takes a bitrate only".into());
        } else {
            self.provider
        };
        if (r.primaries, r.transfer, r.matrix) != (1, 1, 1) {
            return Err("takes Rec. 709 pictures only".into());
        }
        let mut request = Request {
            provider,
            width: r.width,
            height: r.height,
            fps_num: r.rate[0],
            fps_den: r.rate[1],
            frames: u32::try_from(r.frames).map_err(|_| "cannot take so many frames".to_string())?,
            target_kbps: if self.holds || offline { 0 } else { r.bitrate_kbps },
            keyint: r.keyint,
            threads,
        };
        request.validate().map_err(|e| e.to_string())?;
        if matches!(self.shared, Some(svt::Preset::P8Card)) {
            if !(4..=600).contains(&request.frames) || request.keyint < 2 {
                return Err("SVT card needs 4 to 600 frames and a key interval of at least two".into());
            }
            // Key spacing is a maximum. Prefer a whole-group divisor near
            // the cap to avoid an extra key-heavy prefix on short cards.
            let cap = request.keyint.min(24).min(request.frames / 2);
            request.keyint = ((cap / 2 + 1)..=cap).rev().find(|&k| request.frames.is_multiple_of(k)).unwrap_or(cap);
        }
        if matches!(self.shared, Some(svt::Preset::P8Hold | svt::Preset::FfmpegHold))
            && (request.frames > 600 || request.keyint < 2 || request.frames / request.keyint < 2 || !request.frames.is_multiple_of(request.keyint))
        {
            return Err("Shared AV1 hold needs at least two whole groups of two or more frames, at most 600 frames total".into());
        }
        if self.loop_seed {
            aom_loop::validate(request)?;
        }
        Ok(request)
    }

    /// Resolve once, before making the trial from the movie request. An
    /// unknown graph uses the installed encoder's ordinary P10 defaults.
    fn scene_request(&self, r: &HardwareRequest, screen_graphics: &dyn Fn() -> bool) -> Result<(Request, &'static str), String> {
        let mut request = self.request(r)?;
        if request.provider != Provider::SvtAv1P10Screen {
            return Ok((request, ""));
        }
        if screen_graphics() {
            Ok((request, ", graphics span, palette and intra block copy requested, tool use unverified, bytes may change"))
        } else {
            request.provider = Provider::SvtAv1P10;
            Ok((request, ", no graphics hint, standard P10 settings"))
        }
    }

    fn tuned(&self, mut request: Request, graphics: bool) -> (Request, &'static str) {
        if !self.auto_screen {
            return (request, self.name());
        }
        if graphics {
            request.provider = Provider::AomAv1Realtime10Screen;
            (request, "libaom (automatic realtime 10, screen, palette and intra-block copy requested)")
        } else {
            (request, "libaom (automatic realtime 10, default content tune)")
        }
    }

    /// Run the trial and start the encoder for the whole movie.
    pub(super) fn open<'a>(
        &self,
        r: &HardwareRequest,
        by: Instant,
        stop: Option<&'a AtomicBool>,
        earlier: &str,
        hints: super::SceneHints<'_>,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        let declined = HardwareRefusal::Declined;
        let (request, scene) = self.scene_request(r, hints.screen_graphics).map_err(declined)?;
        let (request, name) = self.tuned(request, hints.graphics);
        if let Some(preset) = self.shared {
            if preset.static_delivery() {
                let proven = (hints.one_picture)(by.saturating_duration_since(Instant::now()));
                if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return Err(HardwareRefusal::Stopped);
                }
                if !proven || Instant::now() >= by {
                    return Err(declined(
                        "Shared AV1 hold could not establish one static CPU picture or GPU picture for each possible renderer in time".into(),
                    ));
                }
            }
            let expected_sha256 = self.pin.ok_or_else(|| declined("missing shared helper pin".into()))?;
            let install = Install { executable: &self.program, expected_sha256 };
            return svt::open(preset, install, request, r, by, stop, earlier);
        }
        let sha256 = match self.pin {
            Some(pin) => pin,
            // The adapter hashes the file it runs once more and compares.
            None => {
                let limits = Limits { stop, by: Some(by) };
                limits.discovery()?;
                // Reject pipes and devices before an unpinned preliminary
                // read. Descriptor verification still runs in the adapter.
                if !self.program.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                    return Err(declined("expected a regular software encoder file".into()));
                }
                let result = std::fs::File::open(&self.program).and_then(|mut file| limits.fingerprint(&mut file));
                limits.discovery()?;
                result.map_err(|_| declined("its program cannot be read".into()))?
            }
        };
        let replay_grant = if self.loop_seed { aom_loop::reserve(request)? } else { None };
        let Trial { config, coded_width, frames, samples, groups, probe, offline } = self.trial(request, sha256, r, by, stop)?;
        let first = if self.loop_seed { Request { frames: request.keyint, ..request } } else { request };
        let stream = if self.scene_grain {
            Session::AwaitingScene { request, program: self.program.clone(), sha256 }
        } else {
            Session::Running(holds::Session::start(first, self.program.clone(), sha256).map_err(|e| declined(format!("could not start: {e}")))?)
        };
        let verified = if self.pin.is_some() { "pinned" } else { "not pinned" };
        let timing = if request.provider == Provider::KvazaarHevcScreen {
            format!(", full IDR refresh every {} frames", request.keyint)
        } else {
            groups.as_ref().map_or_else(String::new, |g| format!(", decode lead {} frames, IDR every {} frames", g.order.reorder(), g.interval))
        };
        let parallel = request.hevc_parallelism().map_or_else(String::new, |layout| {
            let mode = match layout {
                HevcParallelism::Wavefront { .. } => "WPP".to_owned(),
                HevcParallelism::Tiles { columns, rows } => format!("{columns}x{rows} uniform tiles"),
            };
            format!(", trial signalled {mode}, {} workers requested, output bytes may change", layout.workers())
        });
        let scale = self
            .fixed_denom()
            .map_or_else(String::new, |d| format!(", trial signalled 8/{d}, coded {coded_width}×{}, output {}×{}", r.height, r.width, r.height));
        let rate = match (request.provider, request.provider.fixed_qp()) {
            (Provider::SvtAv1Offline(crf), _) => {
                format!(
                    "CRF {crf} requested, 3 hierarchical levels, no lookahead or overlays, --lp {} requested (worker count unverified, bytes may change)",
                    request.svt_parallelism_level()
                )
            }
            (Provider::SvtAv1P10 | Provider::SvtAv1P10Screen | Provider::SvtAv1P10Grain8 | Provider::SvtAv1SceneGrain(_), _) => {
                format!(
                    "{} kbps, preset 10 and --lp {} requested (effective settings unverified, bytes may change)",
                    request.target_kbps,
                    request.svt_parallelism_level(),
                )
            }
            (_, Some(qp)) => format!("fixed luma QP {qp}, up to two exact picture states eligible"),
            _ => format!("{} kbps requested", request.target_kbps),
        };
        let description = format!(
            "{} (installed software encoder, sha256 {} {verified}), {rate}, trial of {frames} frames passed{timing}{parallel}{scale}{scene}{earlier}",
            name,
            hex(&sha256),
        );
        let job =
            Job { stream, config, stop, description, offline, den: i64::from(request.fps_den), samples, groups, probe, quality: r.quality, rejected: false };
        if self.loop_seed {
            return Ok(aom_loop::wrap(job, request, self.program.clone(), sha256, replay_grant));
        }
        Ok(Box::new(job))
    }

    fn trial(&self, whole: Request, sha256: [u8; 32], r: &HardwareRequest, by: Instant, stop: Option<&AtomicBool>) -> Result<Trial, HardwareRefusal> {
        let declined = |why: String| HardwareRefusal::Declined(why);
        let failed = |e: Failure| match e {
            Failure::Stopped => HardwareRefusal::Stopped,
            Failure::Late => HardwareRefusal::Declined("its trial timed out".into()),
            Failure::Io(e) => HardwareRefusal::Declined(format!("its trial failed: {e}")),
        };
        let plan = if matches!(whole.provider, Provider::SvtAv1Offline(_)) { Some(r.reordered_av1_trial().map_err(declined)?) } else { None };
        let request = match plan {
            Some(trial) => Request { frames: trial.frames as u32, keyint: trial.keyint, ..whole },
            None => trial_request(whole),
        };
        let limits = Limits { stop, by: Some(by) };
        let mut stream = Stream::start(request, self.program.clone(), sha256).map_err(|e| declined(format!("could not start: {e}")))?;
        let luma = (request.width * request.height) as usize;
        let mut packets = Vec::new();
        let mut state: Option<Box<effectcraft_export::ReorderedAv1>> = None;
        // Discard a checked offline trial packet immediately. Retaining 65
        // compressed frames until admission could dwarf the raw slot budget.
        let mut accept = |batch: Vec<Packet>| -> Result<(), HardwareRefusal> {
            if let Some(plan) = &plan {
                for packet in batch {
                    let sample = av1_sample(&packet.bytes);
                    if let Some(check) = &mut state {
                        check.push(sample).map_err(declined)?;
                    } else {
                        state = Some(Box::new(effectcraft_export::ReorderedAv1::start(plan, sample).map_err(declined)?));
                    }
                }
            } else {
                packets.extend(batch);
            }
            Ok(())
        };
        for i in 0..request.frames {
            // A bar that moves over grey: enough for predicted frames to hold something.
            stream
                .submit(limits, |frame| {
                    if let Some(depth) = request.provider.surface_depth() {
                        packed::trial(frame, request.width as usize, luma, depth, i);
                        return;
                    }
                    frame.y.clear();
                    frame.y.resize(luma, 96);
                    for row in frame.y.chunks_exact_mut(request.width as usize) {
                        row[(i as usize * 4) % 48..][..8].fill(200);
                    }
                    // Trial chroma is constant, even when a slot returns.
                    frame.u.resize(request.chroma_samples(), 128);
                    frame.v.resize(request.chroma_samples(), 128);
                })
                .map_err(failed)?;
            accept(stream.ready().map_err(failed)?)?;
        }
        accept(stream.finish(limits).map_err(failed)?)?;
        if let Some(plan) = plan {
            let proof = state.ok_or_else(|| declined("empty offline AV1 trial".into()))?;
            return Ok(Trial {
                config: proof.trial_config().map_err(declined)?.to_vec(),
                coded_width: plan.width,
                frames: request.frames as usize,
                samples: Samples::new(request.provider),
                groups: None,
                probe: None,
                offline: Some(proof),
            });
        }
        Trial::from_packets(request, &packets, r).map_err(declined)
    }
}

fn trial_request(whole: Request) -> Request {
    if whole.provider.requests_film_grain() {
        // Preserve the actual CBR period for a single group. Otherwise
        // exercise a second key and, only when present, its successor.
        if whole.frames <= whole.keyint {
            return Request { frames: whole.frames.min(2), ..whole };
        }
        let keyint = whole.keyint.min(TRIAL_KEYINT);
        return Request { frames: whole.frames.min(keyint + 2), keyint, ..whole };
    }
    if whole.provider == Provider::KvazaarHevcIntra || whole.provider.fixed_qp().is_some() {
        // Exercise the second IDR when present, without enabling picture
        // overlap during a trial for a single-frame export.
        return Request { frames: whole.frames.min(2), ..whole };
    }
    // For a single group there is no second key deadline to probe. Keep
    // the real period and exercise an inter picture if the movie has one.
    if matches!(
        whole.provider,
        Provider::FfmpegAomRealtime8
            | Provider::FfmpegX265Nv12
            | Provider::FfmpegX265P010
            | Provider::AomAv1Realtime8
            | Provider::AomAv1Realtime10
            | Provider::AomAv1Good6
            | Provider::AomAv1Realtime8Screen
            | Provider::AomAv1Realtime10Screen
            | Provider::AomAv1Good6Screen
            | Provider::AomAv1Superres(_)
            | Provider::KvazaarHevcFast
            | Provider::KvazaarHevcScreen
            | Provider::KvazaarHevcWpp
            | Provider::KvazaarHevcTiles
    ) && whole.frames <= whole.keyint
    {
        return Request { frames: whole.frames.min(2), ..whole };
    }
    // A B trial always needs one full reordered group and the next IDR.
    let keyint = if whole.provider == Provider::KvazaarHevcB8 { TRIAL_KEYINT + 1 } else { whole.keyint.min(TRIAL_KEYINT) };
    Request { frames: keyint + 2, keyint, ..whole }
}

/// The live session must keep the trial's parameter sets. Kvazaar's sets are
/// stripped before muxing, so the export cannot compare them with hvcC later.
struct Trial {
    offline: Option<Box<effectcraft_export::ReorderedAv1>>,
    config: Vec<u8>,
    coded_width: u32,
    frames: usize,
    samples: Samples,
    groups: Option<BGroups>,
    probe: Option<Vec<u8>>,
}

impl Trial {
    fn from_packets(request: Request, packets: &[Packet], r: &HardwareRequest) -> Result<Self, String> {
        if packets.is_empty() {
            return Err("its trial gave no pictures".into());
        }
        let mut samples = Samples::new(request.provider);
        let mut last_key = 0;
        for (i, packet) in packets.iter().enumerate() {
            let key = if request.provider.is_hevc() {
                samples.convert_hevc(&packet.bytes)?.1
            } else {
                // Borrow the trial packet. Only the live mux needs an owned sample.
                effectcraft_export::av1_sample_is_key(av1_sample(&packet.bytes))?
            };
            if key {
                last_key = i;
            } else if i - last_key >= request.keyint as usize {
                return Err("this build does not keep the requested key frame distance".into());
            }
        }
        let data = packets.iter().map(|packet| packet.bytes.as_slice());
        let (config, coded_width) = samples.configuration(data, r).map_err(|e| format!("its trial is not the requested video: {e}"))?;
        if let Some(layout) = request.hevc_parallelism() {
            let tiles = match layout {
                HevcParallelism::Wavefront { .. } => None,
                HevcParallelism::Tiles { columns, rows } => Some([columns, rows]),
            };
            r.validate_hevc_parallelism(&config, tiles)?;
        }
        let groups = if request.provider == Provider::KvazaarHevcB8 {
            let trial = HardwareRequest { frames: u64::from(request.frames), keyint: request.keyint, ..*r };
            let mut order = HevcOrder::new(&trial, &config)?;
            for packet in packets {
                let (data, _) = samples.convert_hevc(&packet.bytes)?;
                order.packet(data)?;
            }
            order.complete()?;
            // A closed encoder may count the IDR separately from the predicted
            // pictures. Require that same convention throughout the real movie.
            let extra = (last_key as u32).checked_sub(request.period()).filter(|&n| n <= 1);
            let Some(extra) = extra.filter(|_| order.saw_reordered_b()) else {
                return Err("the trial did not show reordered B pictures and a closed IDR boundary".into());
            };
            let interval = Request { keyint: r.keyint, ..request }.period() + extra;
            let movie = HardwareRequest { keyint: interval, ..*r };
            Some(BGroups { order: HevcOrder::new(&movie, &config)?, interval })
        } else {
            None
        };
        let probe = if request.provider.fixed_qp().is_some() {
            let mut first_idr = None;
            for packet in packets {
                let (data, _) = samples.convert_hevc(&packet.bytes)?;
                r.validate_intra_qp(&config, &data)?;
                first_idr.get_or_insert(data);
            }
            first_idr
        } else {
            None
        };
        Ok(Self { config, coded_width, frames: packets.len(), samples, groups, probe, offline: None })
    }
}

struct BGroups {
    order: HevcOrder,
    interval: u32,
}

/// Annex B or IVF units to MP4 samples.
#[derive(Clone)]
struct Samples {
    provider: Provider,
    /// VPS, SPS and PPS, which MP4 keeps outside the samples.
    sets: [Vec<u8>; 3],
}

// MP4 omits the empty temporal delimiter at the start of an IVF packet.
fn av1_sample(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0x12, 0]).unwrap_or(bytes)
}

// The wire parser supplies a provisional flag. Both callers require
// Export to validate every reference and the entire configuration.
fn offline_sample(packet: Packet) -> (Vec<u8>, bool) {
    let mut bytes = packet.bytes;
    let skip = bytes.len() - av1_sample(&bytes).len();
    drop(bytes.drain(..skip));
    (bytes, packet.picture == effectcraft_software::Picture::Av1ShownKey)
}

impl Samples {
    fn new(provider: Provider) -> Self {
        Self { provider, sets: Default::default() }
    }

    fn live(&mut self, mut bytes: Vec<u8>) -> Result<(Vec<u8>, bool), String> {
        if self.provider.is_hevc() {
            return self.convert_hevc(&bytes);
        }
        let body = av1_sample(&bytes);
        let key = effectcraft_export::av1_sample_is_key(body)?;
        let skip = bytes.len() - body.len();
        if skip != 0 {
            drop(bytes.drain(..skip));
        }
        Ok((bytes, key))
    }

    fn convert_hevc(&mut self, bytes: &[u8]) -> Result<(Vec<u8>, bool), String> {
        annex_b_sample(&mut self.sets, bytes)
    }

    fn configuration<'a>(&self, trial: impl Iterator<Item = &'a [u8]>, r: &HardwareRequest) -> Result<(Vec<u8>, u32), String> {
        if self.provider.is_hevc() {
            let [vps, sps, pps] = &self.sets;
            return Ok((r.hevc_configuration(vps, sps, pps)?, r.width));
        }
        r.av1_trial(trial.map(av1_sample), self.provider.requests_film_grain(), self.provider.superres_denom())
    }
}

fn annex_b_sample(sets: &mut [Vec<u8>; 3], bytes: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let mut data = Vec::with_capacity(bytes.len() + 16);
    let mut key = false;
    for nal in nals(bytes) {
        let kind = nal.first().ok_or("it has an empty NAL unit")? >> 1 & 0x3f;
        match kind {
            32..=34 => {
                let set = &mut sets[usize::from(kind - 32)];
                if set.is_empty() {
                    set.extend_from_slice(nal);
                } else if set.as_slice() != nal {
                    return Err("its parameter sets changed".into());
                }
                continue;
            }
            35 => continue,
            19 | 20 => key = true,
            _ => {}
        }
        let len = u32::try_from(nal.len()).map_err(|_| "it has an oversized NAL unit")?;
        data.extend_from_slice(&len.to_be_bytes());
        data.extend_from_slice(nal);
    }
    Ok((data, key))
}

/// The NAL units of an Annex B access unit, without start codes and the zeros around them.
fn nals(mut rest: &[u8]) -> impl Iterator<Item = &[u8]> {
    let start = |b: &[u8]| b.windows(3).position(|w| w == [0, 0, 1]);
    rest = start(rest).map_or(&[][..], |at| &rest[at + 3..]);
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = start(rest);
        let nal = &rest[..end.unwrap_or(rest.len())];
        rest = end.map_or(&[][..], |at| &rest[at + 3..]);
        // (a NAL unit never ends in a zero byte)
        Some(&nal[..nal.iter().rposition(|&b| b != 0).map_or(0, |last| last + 1)])
    })
}

#[derive(Debug)]
enum Failure {
    Stopped,
    Late,
    Io(io::Error),
}

impl From<Failure> for ExportError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Stopped => ExportError::Cancelled,
            Failure::Late => ExportError::Encode("the software encoder took too long".into()),
            Failure::Io(e) => ExportError::Encode(format!("the software encoder failed: {e}")),
        }
    }
}

#[derive(Clone, Copy)]
struct Limits<'a> {
    stop: Option<&'a AtomicBool>,
    by: Option<Instant>,
}

impl Limits<'_> {
    fn discovery(self) -> Result<(), HardwareRefusal> {
        match self.check() {
            Ok(()) => Ok(()),
            Err(Failure::Stopped) => Err(HardwareRefusal::Stopped),
            Err(_) => Err(HardwareRefusal::Declined("software helper discovery timed out".into())),
        }
    }

    // A timed-out pipe trial drops Stream and joins the worker. Observe
    // that cancellation between reads even before the child exists.
    fn fingerprint(self, mut reader: impl io::Read) -> io::Result<[u8; 32]> {
        let mut hash = Sha256::new();
        let mut bytes = vec![0u8; 64 * 1024];
        let check = || {
            self.check().map_err(|failure| match failure {
                Failure::Stopped => io::Error::from(io::ErrorKind::Interrupted),
                Failure::Late => io::Error::from(io::ErrorKind::TimedOut),
                Failure::Io(error) => error,
            })
        };
        loop {
            check()?;
            match reader.read(&mut bytes) {
                Ok(0) => {
                    check()?;
                    return Ok(hash.finalize().into());
                }
                Ok(n) => hash.update(&bytes[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn check(self) -> Result<(), Failure> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(Failure::Stopped);
        }
        if self.by.is_some_and(|by| Instant::now() >= by) { Err(Failure::Late) } else { Ok(()) }
    }
}

// Each credit represents either an owned staging allocation or one
// immutable prepared picture. Never keep both in the same slot.
enum Upload {
    Owned(I420),
    Shared(SharedI420, u64),
}

impl Default for Upload {
    fn default() -> Self {
        Self::Owned(I420::default())
    }
}

impl InputPicture for Upload {
    fn view(&self) -> io::Result<InputView<'_>> {
        match self {
            Self::Owned(frame) => frame.view(),
            Self::Shared(frame, pts) => {
                let planes = frame.planes().ok_or_else(|| io::Error::other("missing packed software input"))?;
                Ok(InputView { pts: *pts, planes })
            }
        }
    }
}

impl Upload {
    fn recycle(self) -> I420 {
        match self {
            Self::Owned(frame) => frame,
            Self::Shared(..) => I420::default(),
        }
    }

    fn at(mut self, pts: u64) -> Self {
        match &mut self {
            Self::Owned(frame) => frame.pts = pts,
            Self::Shared(_, time) => *time = pts,
        }
        self
    }
}

/// A running encoder. The adapter asks for frames and hands out packets; its thread turns that
/// around for an export, which gives frames and takes packets.
struct Stream {
    pixels: usize,
    queued: bool,
    frames: Option<SyncSender<Upload>>,
    idle: Receiver<I420>,
    packets: Receiver<Packet>,
    worker: Option<JoinHandle<io::Result<Option<String>>>>,
    pressure: Option<String>,
    cancel: Arc<AtomicBool>,
}

// Only the live source callback may issue credits. It runs after pin
// verification, spawn and pipe setup. Never let a producer race ahead
// of those failures, including on a one-picture job.
fn issue_credits(idle: &SyncSender<I420>, index: u32, frames: u32, previous: Upload) -> io::Result<()> {
    let offer = |frame| idle.try_send(frame).map_err(|_| io::Error::other("could not return software encoder input buffer"));
    if index == 0 {
        offer(I420::default())?;
    }
    if index + 1 < frames {
        offer(previous.recycle())?;
    }
    Ok(())
}

impl Stream {
    fn start(request: Request, program: PathBuf, sha256: [u8; 32]) -> io::Result<Self> {
        // One producer slot plus the adapter's single writer slot.
        // Start empty until the child requests input.
        let (frames, next) = sync_channel::<Upload>(2);
        let (recycle, idle) = sync_channel(2);
        let (done, packets) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        let worker = std::thread::Builder::new().name("software-encoder".into()).spawn(move || {
            let install = Install { executable: &program, expected_sha256: sha256 };
            let mut loans = 0u32;
            let source = |index: u32, previous: Upload| {
                issue_credits(&recycle, index, request.frames, previous)?;
                loop {
                    match next.recv_timeout(POLL) {
                        Ok(frame) => {
                            loans += u32::from(matches!(frame, Upload::Shared(..)));
                            return Ok(frame.at(u64::from(index) * u64::from(request.fps_den)));
                        }
                        Err(RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the export gave too few frames")),
                        Err(RecvTimeoutError::Timeout) if cancelled.load(Ordering::Relaxed) => return Err(io::ErrorKind::Interrupted.into()),
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
            };
            let stage = |packet| done.send(packet).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe));
            let limits = Limits { stop: Some(&cancelled), by: None };
            let drain = effectcraft_software::encode_pictures(request, install, |file| limits.fingerprint(file), &cancelled, source, stage)?;
            let settings = drain.reported_settings.as_deref().unwrap_or("effective codec settings unavailable");
            Ok(Some(format!(
                "{settings}, pipe {} pictures, {} input bytes, {} elementary payload bytes, peak {} outstanding, first packet after {} writer starts, {loans} borrowed I420",
                drain.frames_written, drain.input_bytes, drain.payload_bytes, drain.peak_outstanding, drain.starts_at_first_packet
            )))
        })?;
        Ok(Self {
            pixels: (request.width * request.height) as usize,
            queued: false,
            frames: Some(frames),
            idle,
            packets,
            worker: Some(worker),
            pressure: None,
            cancel,
        })
    }

    /// Why the encoder takes no more frames.
    fn outcome(&mut self) -> Failure {
        self.end().err().unwrap_or_else(|| Failure::Io(io::Error::other("it ended early")))
    }

    fn submit(&mut self, limits: Limits<'_>, fill: impl FnOnce(&mut I420)) -> Result<(), Failure> {
        self.queue(limits, |mut frame| {
            fill(&mut frame);
            Upload::Owned(frame)
        })
    }

    fn queue(&mut self, limits: Limits<'_>, fill: impl FnOnce(I420) -> Upload) -> Result<(), Failure> {
        let Some(frames) = &self.frames else { return Err(Failure::Io(io::Error::other("a frame came after the last one"))) };
        let frame = loop {
            limits.check()?;
            let wait = limits.by.map_or(POLL, |by| POLL.min(by.saturating_duration_since(Instant::now())));
            match self.idle.recv_timeout(wait) {
                Ok(frame) => break frame,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.outcome()),
            }
        };
        limits.check()?;
        let frame = fill(frame);
        limits.check()?;
        match frames.try_send(frame) {
            Ok(()) => {
                self.queued = true;
                Ok(())
            }
            Err(TrySendError::Disconnected(_)) => Err(self.outcome()),
            Err(TrySendError::Full(_)) => Err(Failure::Io(io::Error::other("software encoder input credit lost"))),
        }
    }

    /// The packets that are there, without waiting.
    fn ready(&mut self) -> Result<Vec<Packet>, Failure> {
        let mut out = Vec::new();
        loop {
            match self.packets.try_recv() {
                Ok(packet) => out.push(packet),
                Err(TryRecvError::Empty) => return Ok(out),
                // It can end well only after the last frame, and then these are its last packets.
                Err(TryRecvError::Disconnected) if self.worker.as_ref().is_some_and(|w| !w.is_finished()) => return Ok(out),
                Err(TryRecvError::Disconnected) => return self.end().map(|()| out),
            }
        }
    }

    fn end(&mut self) -> Result<(), Failure> {
        match self.worker.take().map(JoinHandle::join) {
            Some(Ok(Ok(pressure))) => {
                self.pressure = pressure;
                Ok(())
            }
            None => Ok(()),
            Some(Ok(Err(e))) => Err(Failure::Io(e)),
            Some(Err(_)) => Err(Failure::Io(io::Error::other("its worker stopped unexpectedly"))),
        }
    }

    /// Close the input and wait for the rest.
    fn finish(&mut self, limits: Limits<'_>) -> Result<Vec<Packet>, Failure> {
        self.frames = None;
        let mut out = Vec::new();
        loop {
            limits.check()?;
            match self.packets.recv_timeout(POLL) {
                Ok(packet) => out.push(packet),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return self.end().map(|()| out),
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.frames = None;
        // The adapter watches the flag and ends its child, so this wait is short.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A scene trial never launches the live encoder until real luma is
/// available. No producer slot or input is held during estimation.
enum Session {
    AwaitingScene { request: Request, program: PathBuf, sha256: [u8; 32] },
    Running(holds::Session),
}

impl Session {
    fn active(&mut self) -> Result<&mut holds::Session, ExportError> {
        match self {
            Self::Running(stream) => Ok(stream),
            Self::AwaitingScene { .. } => Err(ExportError::Encode("scene grain needs a first picture".into())),
        }
    }
}

struct Job<'a> {
    offline: Option<Box<effectcraft_export::ReorderedAv1>>,
    stream: Session,
    quality: Option<u8>,
    config: Vec<u8>,
    stop: Option<&'a AtomicBool>,
    description: String,
    den: i64,
    samples: Samples,
    groups: Option<BGroups>,
    probe: Option<Vec<u8>>,
    rejected: bool,
}

impl Job<'_> {
    // Resolve scene grain from the actual first luma plane before either
    // input representation can start the live encoder or consume a credit.
    fn submit_planar(&mut self, input: holds::Input<'_>) -> Result<(), ExportError> {
        self.usable()?;
        let limits = Limits { stop: self.stop, by: None };
        if let Session::AwaitingScene { request, program, sha256 } = &self.stream {
            limits.check()?;
            let [y, _, _] = input.planes()?;
            let noise = effectcraft_software::SceneNoise::estimate(request.width, request.height, y)
                .ok_or_else(|| ExportError::Encode("scene grain declined: no consistent noise in flat areas of the first frame".into()))?;
            let provider = Provider::SvtAv1SceneGrain(noise);
            limits.check()?;
            let stream = holds::Session::start(Request { provider, ..*request }, program.clone(), *sha256).map_err(Failure::Io)?;
            // From here onward even an uncertain submission is terminal.
            self.stream = Session::Running(stream);
            self.samples.provider = provider;
        }
        let active = self.stream.active()?;
        if kvazaar::uses_planar_pipe(self.samples.provider)
            && let holds::Input::Planes(planes) = input
            && let holds::Session::Pipe { stream, .. } = active
        {
            return kvazaar::submit(stream, limits, planes);
        }
        Ok(active.submit(input, limits, &mut self.samples)?)
    }

    fn packets(&mut self, batch: holds::Batch) -> Result<Vec<HardwarePacket>, ExportError> {
        let from = match batch {
            holds::Batch::Encoded(packets) => packets,
            holds::Batch::Converted(packets) => return Ok(packets),
        };
        let mut out = Vec::with_capacity(from.len());
        for packet in from {
            let index = packet.index;
            let (data, key) = if matches!(self.samples.provider, Provider::SvtAv1Offline(_)) {
                offline_sample(packet)
            } else {
                self.samples.live(packet.bytes).map_err(|why| ExportError::Encode(format!("the software encoder's picture {}: {why}", index)))?
            };
            if let Some(groups) = &mut self.groups {
                if key != index.is_multiple_of(groups.interval) {
                    return Err(ExportError::Encode("the HEVC encoder changed its forced IDR cadence".into()));
                }
                out.push(groups.order.packet(data).map_err(ExportError::Encode)?);
            } else {
                let at = i64::from(index) * self.den;
                out.push(HardwarePacket { data, pts: at, dts: at, key });
            }
        }
        Ok(out)
    }

    fn usable(&self) -> Result<(), ExportError> {
        if self.rejected { Err(ExportError::Encode("the software encoder was stopped after an unusable picture".into())) } else { Ok(()) }
    }
}

impl HardwareJob for Job<'_> {
    fn description(&self) -> String {
        self.description.clone()
    }
    fn on_hardware(&self) -> bool {
        false
    }
    fn backpressure(&self) -> Option<&str> {
        let Session::Running(holds::Session::Pipe { stream, .. }) = &self.stream else { return None };
        stream.pressure.as_deref()
    }
    fn take_offline_av1_trial(&mut self) -> Option<(u8, Box<effectcraft_export::ReorderedAv1>)> {
        let Provider::SvtAv1Offline(crf) = self.samples.provider else { return None };
        Some((crf, self.offline.take()?))
    }
    fn no_input_dispatched(&self) -> bool {
        // A queued input may already have reached the writer. Even if
        // it disconnects, only the original empty pipe can permit retry.
        matches!(self.stream, Session::AwaitingScene { .. })
            || matches!(&self.stream, Session::Running(holds::Session::Pipe { stream, first: 0, .. }) if !stream.queued)
    }
    fn bit_depth(&self) -> u8 {
        self.samples.provider.surface_depth().unwrap_or(8)
    }
    fn accepts_surface(&self) -> bool {
        self.samples.provider.surface_depth().is_some()
    }
    fn submit_surface(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.submit_packed(packed::Input::Surface(bytes))
    }
    fn submit10(&mut self, y: &[u16], u: &[u16], v: &[u16]) -> Result<(), ExportError> {
        self.submit_packed(packed::Input::Ten([y, u, v]))
    }
    fn av1_superres_denom(&self) -> Option<u8> {
        self.samples.provider.superres_denom()
    }

    fn fixed_luma_qp(&self) -> Option<u8> {
        self.samples.provider.fixed_qp()
    }
    fn intra_qp_probe(&self) -> Option<&[u8]> {
        self.probe.as_deref()
    }
    fn quality_intent(&self) -> Option<u8> {
        self.quality
    }
    fn reused_idrs(&self) -> Option<u32> {
        let Session::Running(stream) = &self.stream else { return None };
        self.fixed_luma_qp().map(|_| stream.reused())
    }
    fn av1_film_grain(&self) -> bool {
        self.samples.provider.requests_film_grain()
    }
    fn av1_scene_grain_level(&self) -> Option<u8> {
        match self.samples.provider {
            Provider::SvtAv1SceneGrain(noise) => Some(noise.strength()),
            _ => None,
        }
    }
    fn codec_config(&self) -> &[u8] {
        &self.config
    }
    fn reorder(&self) -> u32 {
        self.groups.as_ref().map_or(0, |g| g.order.reorder())
    }
    fn accepts_shared_i420(&self) -> bool {
        // SVT1, FAV1 and loop replay have separate HardwareJob implementations.
        // Here both the pipe and held HEVC can retain an immutable picture.
        !self.accepts_surface()
    }
    fn submit_shared_i420(&mut self, picture: SharedI420) -> Result<(), ExportError> {
        self.submit_planar(holds::Input::Shared(&picture))
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<(), ExportError> {
        if self.accepts_surface() {
            return self.submit_packed(packed::Input::Eight([y, u, v]));
        }
        self.submit_planar(holds::Input::Planes([y, u, v]))
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.usable()?;
        let ready = self.stream.active()?.drain(None)?;
        self.packets(ready)
    }
    fn finish(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.usable()?;
        let rest = self.stream.active()?.drain(Some(Limits { stop: self.stop, by: None }))?;
        let packets = self.packets(rest)?;
        if let Some(groups) = &self.groups {
            groups.order.complete().map_err(ExportError::Encode)?;
        }
        Ok(packets)
    }
    fn reject(&mut self, why: &str) {
        log::warn!(target: "effectcraft_host", "stopped the software encoder: {why}");
        self.rejected = true;
        if let Session::Running(stream) = &self.stream {
            stream.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use craft_video::hevc;

    use super::*;

    #[test]
    fn a_blocked_producer_does_not_copy_after_cancellation_deadline_or_disconnect() {
        let (frames, _next) = sync_channel(2);
        let (recycle, idle) = sync_channel(2);
        let (_done, packets) = channel();
        let mut stream =
            Stream { pixels: 4096, queued: false, frames: Some(frames), idle, packets, worker: None, pressure: None, cancel: Arc::new(AtomicBool::new(false)) };
        let stopped = AtomicBool::new(true);
        let limits = Limits { stop: Some(&stopped), by: None };
        assert!(matches!(stream.submit(limits, |_| panic!("cancelled")), Err(Failure::Stopped)));
        let late = Limits { stop: None, by: Some(Instant::now()) };
        assert!(matches!(stream.submit(late, |_| panic!("expired")), Err(Failure::Late)));
        drop(recycle);
        let open = Limits { stop: None, by: None };
        assert!(matches!(stream.submit(open, |_| panic!("disconnected")), Err(Failure::Io(_))));
    }

    #[test]
    fn missing_binary_never_requests_a_picture_even_for_a_single_frame() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("ffmpeg");
        let api = format!("ffmpeg-aom-rt8@sha256:{}", "a5".repeat(32));
        let enc = Software::parse(&api, missing.to_str().unwrap()).unwrap().unwrap();
        let movie = HardwareRequest { frames: 1, ..request(HardwareCodec::Av1) };
        let mut stream = Stream::start(enc.request(&movie).unwrap(), missing, [0xa5; 32]).unwrap();
        let limits = Limits { stop: None, by: Some(Instant::now() + Duration::from_secs(5)) };
        assert!(matches!(stream.submit(limits, |_| panic!("unverified worker requested input")), Err(Failure::Io(_))));
        assert!(!stream.queued);
    }

    #[test]
    fn source_credits_allow_one_lookahead_without_stranding_the_last_frame() {
        for frames in [1, 2, 3, 65] {
            let (idle, credits) = sync_channel(2);
            let mut available = 0;
            for index in 0..frames {
                issue_credits(&idle, index, frames, Upload::default()).unwrap();
                available += credits.try_iter().count();
                assert_eq!(available, (frames - index).min(2) as usize);
                available -= 1;
            }
            assert_eq!(available, 0);
        }
    }

    #[test]
    fn a_failed_first_pipe_submission_can_retry_but_a_queued_picture_cannot() {
        for recipe in [
            Provider::FfmpegAomRealtime8,
            Provider::FfmpegX265Nv12,
            Provider::FfmpegX265P010,
            Provider::AomAv1Good6,
            Provider::SvtAv1P10,
            Provider::SvtAv1P10Screen,
            Provider::SvtAv1P10Grain8,
            Provider::SvtAv1Offline(19),
            Provider::KvazaarHevcFast,
        ] {
            for accepted in [false, true] {
                let (frames, next) = sync_channel(2);
                let (recycle, idle) = sync_channel(2);
                let (_done, packets) = channel();
                recycle.send(I420::default()).unwrap();
                drop(recycle);
                let mut stream = Stream {
                    pixels: 4096,
                    queued: false,
                    frames: Some(frames),
                    idle,
                    packets,
                    worker: None,
                    pressure: None,
                    cancel: Arc::new(AtomicBool::new(false)),
                };
                let limits = Limits { stop: None, by: None };
                if accepted {
                    assert!(stream.submit(limits, |_| {}).is_ok());
                }
                drop(next);
                assert!(stream.submit(limits, |_| {}).is_err());
                let job = Job {
                    offline: None,
                    stream: Session::Running(holds::Session::Pipe { stream, first: 0, den: 1, reused: 0 }),
                    quality: None,
                    config: Vec::new(),
                    stop: None,
                    description: String::new(),
                    den: 1,
                    samples: Samples::new(recipe),
                    groups: None,
                    probe: None,
                    rejected: false,
                };
                assert_eq!(job.accepts_shared_i420(), recipe.surface_depth().is_none());
                assert_eq!(job.no_input_dispatched(), !accepted);
            }
        }
    }

    #[test]
    fn installed_recipes_bind_the_pin_to_the_right_protocol_without_path_search() {
        let dir = std::env::current_exe().unwrap().with_file_name("helpers");
        for (recipe, file) in [
            ("svt-av1", "SvtAv1EncApp"),
            ("svt-av1-offline", "SvtAv1EncApp"),
            ("svt-shm-p8", "effectcraft-svt"),
            ("svt-shm-p8-hold", "effectcraft-svt"),
            ("aom-av1-sr12", "aomenc"),
            ("kvazaar-wpp", "kvazaar"),
        ] {
            let api = format!("{recipe}@sha256:{}", "ab".repeat(32));
            let selected = Software::parse(&api, "installed").unwrap().unwrap();
            assert_eq!(selected.program, dir.join(file));
            assert_eq!(selected.pin, Some([0xab; 32]));
            assert!(Software::parse(recipe, "installed").unwrap().is_err());
            assert!(Software::parse(&api, file).unwrap().is_err());
            let explicit = format!("/opt/approved/{file}");
            assert_eq!(Software::parse(&api, &explicit).unwrap().unwrap().program, PathBuf::from(explicit));
        }
    }

    #[test]
    fn verification_observes_stop_between_reads_and_never_returns_a_partial_pin() {
        struct Partial<'a>(&'a AtomicBool);
        impl io::Read for Partial<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                assert!(!self.0.swap(true, Ordering::Relaxed), "read after stop");
                bytes[0] = 42;
                Ok(1)
            }
        }
        let stop = AtomicBool::new(false);
        let limits = Limits { stop: Some(&stop), by: None };
        assert_eq!(limits.fingerprint(Partial(&stop)).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(matches!(limits.discovery(), Err(HardwareRefusal::Stopped)));
        let expired = Limits { stop: None, by: Some(Instant::now()) };
        assert_eq!(expired.fingerprint(io::empty()).unwrap_err().kind(), io::ErrorKind::TimedOut);
        let bytes = vec![73u8; 150_000];
        let expected: [u8; 32] = Sha256::digest(&bytes).into();
        assert_eq!(Limits { stop: None, by: None }.fingerprint(bytes.as_slice()).unwrap(), expected);
    }

    #[test]
    fn ffmpeg_discovery_is_explicit_pinned_and_limited_to_supported_movies() {
        let api = format!("ffmpeg-aom-rt8@sha256:{}", "a5".repeat(32));
        assert!(Software::parse("ffmpeg-aom-rt8", "/opt/ffmpeg").unwrap().is_err());
        assert!(Software::parse(&api, "ffmpeg").unwrap().is_err());
        assert!(Software::parse(&api, "./helpers/ffmpeg").unwrap().is_err());
        assert!(Software::parse("aom-av1", "installed").unwrap().is_err());
        let enc = Software::parse(&api, "installed").unwrap().unwrap();
        assert_eq!(enc.program, std::env::current_exe().unwrap().with_file_name("helpers").join("ffmpeg"));
        let av1 = request(HardwareCodec::Av1);
        let movie = enc.request(&av1).unwrap();
        assert_eq!(trial_request(movie).provider, Provider::FfmpegAomRealtime8);
        assert!(Software::parse("ffmpeg-shm-rt8", "installed").unwrap().is_err());
        let shared = Software::parse(&api.replace("aom", "shm"), "installed").unwrap().unwrap();
        assert_eq!(shared.program, enc.program.with_file_name("effectcraft-ffmpeg"));
        assert!(matches!(shared.shared, Some(svt::Preset::Ffmpeg)));
        assert_eq!(shared.request(&av1).unwrap().provider, movie.provider);
        for unsupported in [
            request(HardwareCodec::Hevc),
            HardwareRequest { bit_depth: 10, ..av1 },
            HardwareRequest { width: 127, ..av1 },
            HardwareRequest { quality: Some(80), ..av1 },
            HardwareRequest { matrix: 9, ..av1 },
        ] {
            assert!(enc.request(&unsupported).is_err());
        }
    }

    #[test]
    fn static_ffmpeg_requires_a_pin_whole_groups_and_a_render_proof() {
        let api = "ffmpeg-shm-rt8-hold";
        assert!(Software::parse(api, "installed").unwrap().is_err());
        let enc = Software::parse(&format!("{api}@sha256:{}", "ab".repeat(32)), "installed").unwrap().unwrap();
        assert_eq!(enc.program.file_name().unwrap(), "effectcraft-ffmpeg");
        let movie = HardwareRequest { frames: 600, keyint: 60, ..request(HardwareCodec::Av1) };
        let plan = enc.request(&movie).unwrap();
        assert_eq!(plan.provider, Provider::FfmpegAomRealtime8);
        assert_eq!(plan.keyint, movie.keyint);
        for bad in [
            HardwareRequest { frames: 59, ..movie },
            HardwareRequest { frames: 599, ..movie },
            HardwareRequest { frames: 660, ..movie },
            HardwareRequest { quality: Some(70), ..movie },
            HardwareRequest { bit_depth: 10, ..movie },
            HardwareRequest { codec: HardwareCodec::Hevc, ..movie },
        ] {
            assert!(enc.request(&bad).is_err());
        }
        let hints = super::super::SceneHints::new(super::super::nvenc::Scene::Unknown, false, &|_| false, &|_| 0, &|| false);
        let result = enc.open(&movie, Instant::now() + Duration::from_secs(1), None, "", hints);
        assert!(matches!(result, Err(HardwareRefusal::Declined(why)) if why.contains("static CPU picture")));
    }

    #[test]
    fn static_svt_needs_a_pin_whole_groups_and_a_cpu_hold_before_startup() {
        let parse = |api| Software::parse(api, "/unused/effectcraft-svt");
        assert!(parse("svt-shm-p8-hold").is_some_and(|r| r.is_err()));
        let api = format!("svt-shm-p8-hold@sha256:{}", "23".repeat(32));
        let enc = parse(&api).unwrap().unwrap();
        let av1 = HardwareRequest { frames: 600, keyint: 24, ..request(HardwareCodec::Av1) };
        assert!(enc.request(&av1).is_ok());
        for bad in [
            HardwareRequest { frames: 24, ..av1 },
            HardwareRequest { frames: 599, ..av1 },
            HardwareRequest { frames: 624, ..av1 },
            HardwareRequest { keyint: 1, ..av1 },
            HardwareRequest { bit_depth: 10, ..av1 },
            HardwareRequest { width: 127, ..av1 },
            HardwareRequest { quality: Some(80), ..av1 },
        ] {
            assert!(enc.request(&bad).is_err());
        }
        let hints = super::super::SceneHints::new(super::super::nvenc::Scene::Unknown, false, &|_| false, &|_| 0, &|| false);
        let result = enc.open(&av1, Instant::now() + Duration::from_secs(1), None, "", hints);
        assert!(matches!(result, Err(HardwareRefusal::Declined(why)) if why.contains("static CPU picture")));
    }

    #[test]
    fn pinned_svt_card_bounds_the_seed_and_keeps_the_caller_sync_limit() {
        let parse = |api| Software::parse(api, "/unused/effectcraft-svt");
        assert!(parse("svt-shm-p8-card").unwrap().is_err());
        let enc = parse(&format!("svt-shm-p8-card@sha256:{}", "42".repeat(32))).unwrap().unwrap();
        let av1 = request(HardwareCodec::Av1);
        for frames in [4, 5, 11, 12, 59, 60, 121, 599, 600] {
            for keyint in [2, 7, 60] {
                let r = HardwareRequest { frames, keyint, ..av1 };
                let seed = enc.request(&r).unwrap().keyint;
                assert!((2..=keyint).contains(&seed));
                assert!(2 * u64::from(seed) <= frames);
            }
        }
        let short = HardwareRequest { frames: 11, ..av1 };
        let hints = super::super::SceneHints::new(super::super::nvenc::Scene::Unknown, false, &|_| false, &|_| 0, &|| false);
        let refused = enc.open(&short, Instant::now() + Duration::from_secs(1), None, "", hints);
        assert!(matches!(refused, Err(HardwareRefusal::Declined(why)) if why.contains("static")));
        for bad in [av1, HardwareRequest { frames: 601, ..av1 }, HardwareRequest { keyint: 1, ..short }, HardwareRequest { bit_depth: 10, ..short }] {
            assert!(enc.request(&bad).is_err());
        }
    }

    #[test]
    fn shared_input_requires_a_pin_and_preserves_the_av1_refusals() {
        let parse = |api| Software::parse(api, "/opt/effectcraft-svt");
        assert!(parse("svt-shm-p8").is_some_and(|r| r.is_err()));
        assert!(parse("svt-shm-p12").is_none());
        let av1 = request(HardwareCodec::Av1);
        let api = format!("svt-shm-p8@sha256:{}", "fe".repeat(32));
        let enc = parse(&api).expect("shared helper").expect("pin");
        assert!(enc.request(&av1).is_ok());
        for bad in [
            HardwareRequest { bit_depth: 10, ..av1 },
            HardwareRequest { quality: Some(60), ..av1 },
            HardwareRequest { width: 127, ..av1 },
            HardwareRequest { codec: HardwareCodec::Hevc, ..av1 },
        ] {
            assert!(enc.request(&bad).is_err());
        }
    }

    fn request(codec: HardwareCodec) -> HardwareRequest {
        HardwareRequest {
            codec,
            bit_depth: 8,
            quality: None,
            frames: 3,
            width: 128,
            height: 80,
            rate: [30, 1],
            bitrate_kbps: 1000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    #[test]
    fn offline_svt_requires_a_pinned_pipe_and_an_explicit_quality_request() {
        let parse = |name: &str| Software::parse(name, "/opt/SvtAv1EncApp").unwrap();
        assert!(parse("svt-av1-offline").is_err());
        let recipe = parse(&format!("svt-av1-offline@sha256:{}", "ab".repeat(32))).unwrap();
        let movie = HardwareRequest { frames: 60, quality: Some(70), ..request(HardwareCodec::Av1) };
        let accepted = recipe.request(&movie).unwrap();
        assert_eq!(accepted.provider, Provider::SvtAv1Offline(movie.offline_av1_crf().unwrap()));
        assert_eq!(accepted.target_kbps, 0);
        assert!(recipe.request(&HardwareRequest { quality: None, ..movie }).is_err());
        assert!(recipe.request(&HardwareRequest { frames: 32, ..movie }).is_err());
        assert!(recipe.request(&HardwareRequest { bit_depth: 10, ..movie }).is_err());
        assert!(recipe.request(&HardwareRequest { codec: HardwareCodec::Hevc, ..movie }).is_err());
        assert!(parse("svt-av1").unwrap().request(&movie).is_err());
    }

    #[test]
    fn only_a_pinned_scene_recipe_queries_graphics_and_the_trial_follows_the_movie() {
        let parse = |name: &str| Software::parse(name, "/opt/SvtAv1EncApp").unwrap();
        assert!(parse("svt-av1-scene").is_err());
        let scene = parse(&format!("svt-av1-scene@sha256:{}", "ab".repeat(32))).unwrap();
        let plain = parse("svt-av1").unwrap();
        let av1 = request(HardwareCodec::Av1);
        let unused = || -> bool { panic!("unexpected graph query") };
        let (baseline, _) = plain.scene_request(&av1, &unused).unwrap();
        let (ordinary, _) = scene.scene_request(&av1, &|| false).unwrap();
        let (graphics, _) = scene.scene_request(&av1, &|| true).unwrap();
        assert_eq!(ordinary.provider, baseline.provider);
        assert_ne!(graphics.provider, baseline.provider);
        assert_eq!(trial_request(graphics).provider, graphics.provider);
        assert_eq!(trial_request(ordinary).provider, baseline.provider);
        for bad in [
            HardwareRequest { bit_depth: 10, ..av1 },
            HardwareRequest { width: 127, ..av1 },
            HardwareRequest { quality: Some(80), ..av1 },
            HardwareRequest { transfer: 16, ..av1 },
            HardwareRequest { codec: HardwareCodec::Hevc, ..av1 },
        ] {
            assert!(scene.scene_request(&bad, &unused).is_err());
        }
    }

    #[test]
    fn only_explicit_pinned_fixed_scale_attempts_an_odd_av1_trial() {
        let parse = |name: &str| Software::parse(name, "/opt/aomenc").unwrap();
        let pin = "ab".repeat(32);
        assert!(parse("aom-av1-sr12").is_err());
        for d in ["8", "17", "09", "+9"] {
            assert!(parse(&format!("aom-av1-sr{d}@sha256:{pin}")).is_err());
        }
        let odd = HardwareRequest { width: 641, height: 359, ..request(HardwareCodec::Av1) };
        assert!(parse("aom-av1-good6").unwrap().request(&odd).is_err());
        for d in 9..=16 {
            let enc = parse(&format!("aom-av1-sr{d}@sha256:{pin}")).unwrap();
            let trial = trial_request(enc.request(&odd).unwrap());
            assert_eq!((trial.width, trial.height, trial.provider.superres_denom()), (odd.width, odd.height, Some(d)));
            assert!(enc.request(&HardwareRequest { bit_depth: 10, ..odd }).is_err());
            assert!(enc.request(&HardwareRequest { quality: Some(60), ..odd }).is_err());
        }
    }

    #[test]
    fn film_grain_trial_respects_short_movies_key_deadlines_and_rate() {
        for (name, path) in [("svt-av1-grain8", "/opt/SvtAv1EncApp"), ("svt-av1-scene-grain", "/opt/SvtAv1EncApp"), ("aom-av1-luma-grain", "/opt/aomenc")] {
            let spec = format!("{name}@sha256:{}", "ab".repeat(32));
            let encoder = Software::parse(&spec, path).unwrap().unwrap();
            let av1 = request(HardwareCodec::Av1);
            for bitrate_kbps in [0, 49, 100_001] {
                assert!(encoder.request(&HardwareRequest { bitrate_kbps, ..av1 }).is_err());
            }
            for bitrate_kbps in [50, 1200, 100_000] {
                for keyint in [1, 2, 7, 8, 60] {
                    for frames in [1, 2, keyint, keyint + 1, keyint + 2, 600] {
                        let whole = encoder.request(&HardwareRequest { frames: u64::from(frames), keyint, bitrate_kbps, ..av1 }).unwrap();
                        let trial = trial_request(whole);
                        assert!(trial.frames <= whole.frames);
                        assert_eq!(Request { frames: whole.frames, keyint, ..trial }, whole);
                        if frames <= keyint {
                            assert_eq!(trial.keyint, keyint);
                            assert_eq!(trial.frames, frames.min(2));
                        } else {
                            assert!(trial.keyint <= keyint && trial.frames > trial.keyint);
                            assert!(trial.frames <= TRIAL_KEYINT + 2);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn film_grain_requires_explicit_pinned_av1_and_rejects_a_plain_trial() {
        let av1 = request(HardwareCodec::Av1);
        let mut cfg = craft_video::av1::EncoderConfig::new(av1.width, av1.height, 30, 1);
        (cfg.color_primaries, cfg.transfer_characteristics, cfg.matrix_coefficients) = (1, 1, 1);
        let mut enc = craft_video::av1::Encoder::new(cfg).unwrap();
        let frame = craft_video::av1::Frame { y: &[96; 128 * 80], u: &[128; 64 * 40], v: &[128; 64 * 40], y_stride: 128, uv_stride: 64 };
        let key = enc.encode(&frame).unwrap().data;
        for (plain, grain, path) in [
            ("svt-av1", "svt-av1-grain8", "/opt/SvtAv1EncApp"),
            ("svt-av1", "svt-av1-scene-grain", "/opt/SvtAv1EncApp"),
            ("aom-av1", "aom-av1-luma-grain", "/opt/aomenc"),
        ] {
            assert!(Software::parse(grain, path).unwrap().is_err());
            let pin = "ab".repeat(32);
            let parse = |api: &str| Software::parse(&format!("{api}@sha256:{pin}"), path).unwrap().unwrap();
            let grain = parse(grain);
            for bad in [
                HardwareRequest { bit_depth: 10, ..av1 },
                HardwareRequest { height: 81, ..av1 },
                HardwareRequest { quality: Some(80), ..av1 },
                HardwareRequest { transfer: 16, ..av1 },
                HardwareRequest { codec: HardwareCodec::Hevc, ..av1 },
            ] {
                assert!(grain.request(&bad).is_err());
            }
            for encoder in [Software::parse(plain, path).unwrap().unwrap(), parse(plain)] {
                assert!(Samples::new(encoder.request(&av1).unwrap().provider).configuration(std::iter::once(key.as_slice()), &av1).is_ok());
            }
            assert!(Samples::new(grain.request(&av1).unwrap().provider).configuration(std::iter::once(key.as_slice()), &av1).is_err());
        }
    }

    #[test]
    fn a_clean_scene_declines_before_a_live_encoder_can_receive_input() {
        let spec = format!("svt-av1-scene-grain@sha256:{}", "ab".repeat(32));
        let software = Software::parse(&spec, "/opt/SvtAv1EncApp").unwrap().unwrap();
        let request = software.request(&request(HardwareCodec::Av1)).unwrap();
        let mut job = Job {
            offline: None,
            stream: Session::AwaitingScene { request, program: software.program, sha256: [0; 32] },
            config: Vec::new(),
            stop: None,
            description: String::new(),
            den: 1,
            samples: Samples::new(request.provider),
            groups: None,
            quality: None,
            probe: None,
            rejected: false,
        };
        assert!(job.accepts_shared_i420());
        let chroma = [128; 64 * 40];
        let result = job.submit(&[96; 128 * 80], &chroma, &chroma);
        assert!(matches!(result, Err(ExportError::Encode(reason)) if reason.contains("scene grain declined")));
        assert!(job.no_input_dispatched());
        assert!(job.av1_scene_grain_level().is_none());
    }

    #[test]
    fn a_pin_and_an_absolute_program_are_checked_before_an_export() {
        let name = |spec: &str| Software::parse(spec, "/opt/enc").map(|s| s.map(|s| (s.name(), s.pin)));
        assert!(name("nvenc").is_none());
        assert_eq!(name("SVT-AV1"), Some(Ok(("SVT-AV1", None))));
        let digits = "0f".repeat(32);
        assert_eq!(name(&format!("kvazaar@sha256:{digits}")), Some(Ok(("Kvazaar", Some([15; 32])))));
        for bad in ["sha256:", "sha256:zz", &digits, &format!("sha256:{digits}00")] {
            assert!(name(&format!("aom-av1@{bad}")).is_some_and(|r| r.is_err()), "{bad}");
        }
        assert!(Software::parse("svt-av1", "SvtAv1EncApp").is_some_and(|r| r.is_err()));
    }

    #[test]
    fn graphics_hint_is_local_to_the_automatic_recipe_and_one_job() {
        let parse = |api: &str| Software::parse(&format!("{api}@sha256:{}", "ab".repeat(32)), "/opt/aomenc").unwrap().unwrap();
        let av1 = HardwareRequest { frames: 120, ..request(HardwareCodec::Av1) };
        assert!(Software::parse("aom-av1-rt10-auto", "/opt/aomenc").unwrap().is_err());
        let auto = parse("aom-av1-rt10-auto");
        let base = auto.request(&av1).unwrap();
        let (graphics, label) = auto.tuned(base, true);
        assert!(label.contains("screen"));
        assert_eq!(graphics, Request { provider: Provider::AomAv1Realtime10Screen, ..base });
        assert_eq!(auto.tuned(base, false).0, base);
        for api in ["aom-av1-rt10", "aom-av1-good6-screen", "aom-av1-rt10-loop"] {
            let fixed = parse(api);
            let whole = fixed.request(&av1).unwrap();
            assert_eq!(fixed.tuned(whole, true), fixed.tuned(whole, false));
        }
    }

    #[test]
    fn screen_trials_keep_the_requested_tune_and_refuse_unsupported_input() {
        let av1 = request(HardwareCodec::Av1);
        for api in ["aom-av1-rt8-screen", "aom-av1-rt10-screen", "aom-av1-good6-screen"] {
            let parse = |name| Software::parse(name, "/opt/aomenc").unwrap();
            assert!(parse(api).is_err());
            let encoder = parse(&format!("{api}@sha256:{}", "ab".repeat(32))).unwrap();
            assert!(encoder.name().contains("screen"));
            let whole = encoder.request(&av1).unwrap();
            let short = trial_request(Request { frames: whole.keyint, ..whole });
            assert!(short.frames < whole.keyint);
            assert_eq!(short.provider, whole.provider);
            assert_eq!(trial_request(whole).provider, whole.provider);
            for r in [HardwareRequest { bit_depth: 10, ..av1 }, HardwareRequest { width: 1919, ..av1 }, HardwareRequest { height: 1079, ..av1 }] {
                assert!(encoder.request(&r).is_err());
            }
        }
    }

    #[test]
    fn trial_crosses_a_second_key_only_when_the_movie_needs_it() {
        for (api, codec) in
            [("aom-av1", HardwareCodec::Av1), ("aom-av1-rt10", HardwareCodec::Av1), ("aom-av1-good6", HardwareCodec::Av1), ("kvazaar", HardwareCodec::Hevc)]
        {
            let encoder = Software::parse(api, "/opt/enc").unwrap().unwrap();
            let whole = encoder.request(&request(codec)).unwrap();
            let single = Request { frames: 1, ..whole };
            assert_eq!(trial_request(single), single);
            let group = Request { frames: whole.keyint, ..whole };
            let short = trial_request(group);
            assert_eq!(short.keyint, whole.keyint);
            assert!(short.frames > 1 && short.frames < group.frames);
            let long = trial_request(Request { frames: group.frames + 1, ..whole });
            assert!(long.frames > long.keyint && long.frames < group.frames);
        }
    }

    #[test]
    fn b_trial_must_observe_a_full_pair_of_idrs_even_for_a_short_movie() {
        let encoder = Software::parse("kvazaar-b8", "/opt/kvazaar").unwrap().unwrap();
        let r = request(HardwareCodec::Hevc);
        assert!(encoder.request(&HardwareRequest { keyint: 8, ..r }).is_err());
        for keyint in [9, 16, 17, 60, 100_000] {
            let whole = encoder.request(&HardwareRequest { keyint, ..r }).unwrap();
            assert!(whole.period() < keyint && whole.period().is_multiple_of(8));
            let trial = trial_request(whole);
            assert!(trial.validate().is_ok());
            assert!(trial.frames > trial.period() + 1 && trial.frames > whole.frames);
        }
    }

    #[test]
    fn what_a_recipe_cannot_say_is_declined_and_not_dropped() {
        let encoder = |api| Software::parse(api, "/opt/enc").expect("an encoder").expect("a program");
        assert!(encoder("svt-av1").request(&request(HardwareCodec::Av1)).is_ok());
        assert!(encoder("svt-av1").request(&request(HardwareCodec::Hevc)).is_err());
        assert!(encoder("kvazaar").request(&request(HardwareCodec::Av1)).is_err());
        let av1 = request(HardwareCodec::Av1);
        for r in [
            HardwareRequest { bit_depth: 10, ..av1 },
            HardwareRequest { quality: Some(70), ..av1 },
            HardwareRequest { matrix: 9, ..av1 },
            HardwareRequest { height: 82, width: 32, ..av1 },
            HardwareRequest { width: 1919, ..av1 },
            HardwareRequest { height: 1079, ..av1 },
        ] {
            for api in ["aom-av1", "aom-av1-rt10", "aom-av1-good6"] {
                assert!(encoder(api).request(&r).is_err(), "{api} {r:?}");
            }
        }
    }

    #[test]
    fn held_pictures_cannot_replace_a_rate_controlled_job() {
        let parse = |name| Software::parse(name, "/opt/kvazaar").unwrap();
        assert!(parse("kvazaar-holds").is_err());
        let holds = parse(&format!("kvazaar-holds@sha256:{}", "ab".repeat(32))).unwrap();
        let rate = HardwareRequest { keyint: 1, ..request(HardwareCodec::Hevc) };
        assert!(holds.request(&rate).is_err());
        let quality = HardwareRequest { quality: Some(72), ..rate };
        let accepted = holds.request(&quality).unwrap();
        assert_eq!(accepted.provider.fixed_qp(), quality.hevc_cqp());
        assert!(Request { target_kbps: rate.bitrate_kbps, ..accepted }.validate().is_err());
        assert!(holds.request(&HardwareRequest { keyint: 2, ..quality }).is_err());
        assert!(holds.request(&HardwareRequest { bit_depth: 10, ..quality }).is_err());
    }

    #[test]
    fn all_intra_needs_explicit_pinned_single_picture_groups() {
        let parse = |name| Software::parse(name, "/opt/kvazaar").unwrap();
        assert!(parse("kvazaar-intra").is_err());
        let encoder = parse(&format!("kvazaar-intra@sha256:{}", "ab".repeat(32))).unwrap();
        let inter = request(HardwareCodec::Hevc);
        assert!(encoder.request(&inter).is_err());
        let intra = HardwareRequest { keyint: 1, ..inter };
        for frames in [1, 2, 60] {
            let whole = encoder.request_with_budget(&HardwareRequest { frames, ..intra }, 4).unwrap();
            let trial = trial_request(whole);
            assert_eq!(trial.frames > 1, frames > 1);
            assert_eq!(trial.period(), whole.period());
            assert!(trial.frames <= whole.frames);
        }
        for bad in [
            HardwareRequest { bit_depth: 10, ..intra },
            HardwareRequest { height: 81, ..intra },
            HardwareRequest { quality: Some(80), ..intra },
            HardwareRequest { codec: HardwareCodec::Av1, ..intra },
        ] {
            assert!(encoder.request(&bad).is_err());
        }
    }

    #[test]
    fn parallel_modes_keep_hevc_refusals_and_the_live_layout_in_short_trials() {
        let r = HardwareRequest { width: 1920, height: 1080, ..request(HardwareCodec::Hevc) };
        for api in ["kvazaar-wpp", "kvazaar-tiles"] {
            let encoder = Software::parse(api, "/opt/kvazaar").unwrap().unwrap();
            assert!(encoder.request_with_budget(&r, 1).is_err());
            let whole = encoder.request_with_budget(&r, 4).unwrap();
            let trial = trial_request(whole);
            assert!(trial.frames < whole.frames);
            assert_eq!(trial.hevc_parallelism(), whole.hevc_parallelism());
            for bad in [
                HardwareRequest { bit_depth: 10, ..r },
                HardwareRequest { width: 1025, ..r },
                HardwareRequest { codec: HardwareCodec::Av1, ..r },
                HardwareRequest { quality: Some(80), ..r },
            ] {
                assert!(encoder.request_with_budget(&bad, 4).is_err());
            }
        }
    }

    #[test]
    fn live_av1_keeps_the_packet_allocation_and_rejects_extra_delimiters() {
        use craft_video::av1;

        let mut encoder = av1::Encoder::new(av1::EncoderConfig::new(64, 64, 30, 1)).unwrap();
        let mut samples = Samples::new(Provider::AomAv1Realtime10);
        for level in [40, 90] {
            let picture = av1::Frame { y: &[level; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
            let encoded = encoder.encode(&picture).unwrap();
            for prefix in [&[][..], &[0x12, 0][..]] {
                let input = [prefix, &encoded.data].concat();
                let allocation = input.as_ptr();
                let (converted, key) = samples.live(input).unwrap();
                assert_eq!(converted.as_ptr(), allocation);
                assert_eq!(converted, encoded.data);
                assert_eq!(key, encoded.keyframe);
            }
            assert!(samples.live([&[0x12, 0, 0x12, 0][..], &encoded.data].concat()).is_err());
        }
        assert!(samples.live(vec![0x12, 0, 0x32, 2, 0x30]).is_err());
    }

    /// The parameter sets of a real stream come out as the configuration, and its samples unchanged.
    #[test]
    fn annex_b_becomes_the_samples_and_configuration_of_the_same_movie() {
        let r = request(HardwareCodec::Hevc);
        let mut enc = hevc::Encoder::new(hevc::EncoderConfig::new(r.width, r.height, 30, 1)).expect("encoder");
        let config = craft_media::isobmff::HevcConfig::parse(&enc.hvcc()).expect("hvcC");
        let mut samples = Samples::new(Provider::KvazaarHevcFast);
        let mut first = Vec::new();
        let mut shot = Vec::new();
        for (i, v) in [40u16, 90, 200].into_iter().enumerate() {
            let (y, c) = (vec![v; 128 * 80], vec![128u16; 64 * 40]);
            let sample = enc.encode(&hevc::Frame { y: &y, u: &c, v: &c, y_stride: 128, uv_stride: 64 }).expect("picture");
            let mut units = vec![0, 0, 0, 1, 0x46, 1, 0x50];
            let sets = [config.vps(), config.sps(), config.pps()].concat();
            for set in if i == 0 { &sets[..] } else { &[] } {
                units.extend_from_slice(&[0, 0, 0, 1]);
                units.extend_from_slice(set);
            }
            let mut rest = &sample.data[..];
            while let Some((len, tail)) = rest.split_first_chunk::<4>() {
                let (nal, tail) = tail.split_at(u32::from_be_bytes(*len) as usize);
                units.extend_from_slice(&[0, 0, 1]);
                units.extend_from_slice(nal);
                rest = tail;
            }
            let at = i as i64 * i64::from(r.rate[1]);
            shot.push(HardwarePacket { data: sample.data.clone(), pts: at, dts: at, key: sample.keyframe });
            assert_eq!(samples.convert_hevc(&units), Ok((sample.data, sample.keyframe)), "picture {i}");
            if i == 0 {
                first = units;
            }
        }
        let (record, _) = samples.configuration(std::iter::once(first.as_slice()), &r).expect("configuration");
        r.closed_shot_entry(&record, &shot).unwrap();
        assert!(r.closed_shot_entry(&record, &shot[..2]).is_err());
        shot[1].pts += 1;
        assert!(r.closed_shot_entry(&record, &shot).is_err());
        shot[1].pts -= 1;
        shot[1].data = shot[0].data.clone();
        shot[1].key = true;
        assert!(r.closed_shot_entry(&record, &shot).is_err());
        // A helper that silently ignored the grid request must fail admission.
        assert!(r.validate_hevc_parallelism(&record, Some([2, 2])).is_err());
        let record = craft_media::isobmff::HevcConfig::parse(&record).expect("hvcC");
        assert_eq!((record.vps(), record.sps(), record.pps()), (config.vps(), config.sps(), config.pps()));
        assert_eq!(
            (record.general_profile_idc, record.general_level_idc, record.general_constraint_indicator_flags),
            (config.general_profile_idc, config.general_level_idc, config.general_constraint_indicator_flags)
        );
        // A set that changes in the middle of the movie would need a second sample description.
        let mut changed = first.clone();
        let last = changed.iter().position(|&b| b == 0x44).expect("a PPS") + 2;
        changed[last] ^= 0x10;
        assert!(samples.convert_hevc(&changed).is_err());

        // The very first live IDR may already disagree with the separate trial process.
        let encoder = Software::parse("kvazaar", "/opt/kvazaar").unwrap().unwrap();
        let packet = Packet { index: 0, grid_pts: 0, picture: effectcraft_software::Picture::HevcIdr, bytes: first };
        let mut trial = Trial::from_packets(encoder.request(&r).unwrap(), &[packet], &r).unwrap();
        assert!(trial.samples.convert_hevc(&changed).is_err());
    }
}
