//! Native Linux trial. The installed encoder itself is the isolated child.
//! No provider discovery or automatic fallback. The optional ladder trial writes provisional IVF.
#![cfg(target_os = "linux")]

pub mod ladder;
mod packets;
mod process;
mod provider;
mod ring;
mod scene;
mod svt;

pub use packets::{Av1Grid, read_reordered_ivf};
pub use ring::{CapabilityReceipt, PlanesMut, RingUsage, encode_into, probe};
pub use scene::SceneNoise;
pub use svt::{SVT_VERSION, SvtColor, SvtTier};

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Each variant selects a fixed CLI recipe. No free-form arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    SvtAv1P10,
    /// Explicit quality-only pipe. Hidden references require a separate
    /// full Export trial and a stateful sample validator.
    SvtAv1Offline(u8),
    /// Explicit offline trial. Budget is available RAM reserved for this encoder.
    SvtAv1Tier {
        tier: SvtTier,
        color: SvtColor,
        ram_bytes: u64,
    },
    /// Request palette and intra block copy search for a graphics span.
    SvtAv1P10Screen,
    /// Experimental denoise and decoder-side grain synthesis on noisy footage.
    SvtAv1P10Grain8,
    /// Denoise strength estimated from the opening picture of a noisy shot.
    SvtAv1SceneGrain(SceneNoise),
    /// Pinned FFmpeg CLI, raw I420 input and AV1 IVF output.
    FfmpegAomRealtime8,
    /// Closed, low-delay HEVC over the same FFmpeg port. Tight NV12 or P010LE.
    FfmpegX265Nv12,
    FfmpegX265P010,
    AomAv1Realtime8,
    /// A new output texture for clean masters. No analysis or denoising.
    AomAv1LumaGrain,
    AomAv1Realtime10,
    AomAv1Good6,
    AomAv1Realtime8Screen,
    AomAv1Realtime10Screen,
    AomAv1Good6Screen,
    /// Good 6 with the same fixed denominator for every key and inter picture.
    AomAv1Superres(u8),
    KvazaarHevcFast,
    /// Main screen content with periodic closed IDRs and no fractional search.
    KvazaarHevcScreen,
    /// Ultrafast all-IDR proxy encoding. Requires a one-picture key interval.
    KvazaarHevcIntra,
    /// Independent fixed-QP IDRs for exact repeated inputs, without rate control.
    KvazaarHevcFixed(u8),
    KvazaarHevcWpp,
    KvazaarHevcTiles,
    /// Closed random-access groups. Only a POC-aware consumer can mux these.
    KvazaarHevcB8,
}

impl Provider {
    pub fn superres_denom(self) -> Option<u8> {
        match self {
            Self::AomAv1Superres(d) => Some(d),
            _ => None,
        }
    }

    pub fn requests_film_grain(self) -> bool {
        matches!(self, Self::SvtAv1P10Grain8 | Self::SvtAv1SceneGrain(_) | Self::AomAv1LumaGrain)
    }

    pub fn is_hevc(self) -> bool {
        matches!(
            self,
            Self::FfmpegX265Nv12
                | Self::FfmpegX265P010
                | Self::KvazaarHevcFast
                | Self::KvazaarHevcScreen
                | Self::KvazaarHevcIntra
                | Self::KvazaarHevcFixed(_)
                | Self::KvazaarHevcB8
                | Self::KvazaarHevcWpp
                | Self::KvazaarHevcTiles
        )
    }

    /// Packed routes consume tight Y and interleaved UV at the requested depth.
    pub fn surface_depth(self) -> Option<u8> {
        match self {
            Self::FfmpegX265Nv12 => Some(8),
            Self::FfmpegX265P010 => Some(10),
            _ => None,
        }
    }

    pub fn fixed_qp(self) -> Option<u8> {
        if let Self::KvazaarHevcFixed(qp) = self { Some(qp) } else { None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub provider: Provider,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub frames: u32,
    /// Zero for fixed-QP HEVC or offline AV1 CRF.
    pub target_kbps: u32,
    /// The most frames from one key picture to the next.
    pub keyint: u32,
    /// Worker threads the encoder may start, where its CLI takes a number.
    pub threads: u32,
}

/// The mutually exclusive Main-profile layouts requested by the parallel recipes.
/// Worker counts are budgets, not measurements of the installed encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HevcParallelism {
    Wavefront { workers: u32 },
    Tiles { columns: u32, rows: u32 },
}

impl HevcParallelism {
    pub fn workers(self) -> u32 {
        match self {
            Self::Wavefront { workers } => workers,
            Self::Tiles { columns, rows } => columns.saturating_mul(rows),
        }
    }
}

impl Request {
    // Kvazaar uses 64-pixel CTUs. Each new row starts two CTUs behind
    // its predecessor. A delayed packet or a queued B picture adds no
    // workers. Only the independent intra recipe can overlap two frames.
    fn wavefront_workers(self, overlap: bool) -> u32 {
        let active_rows = self.height.div_ceil(64).min(self.width.div_ceil(128));
        self.threads.min(active_rows * (1 + u32::from(overlap)))
    }

    /// The explicit trial and movie layout, if admissible. Ordinary
    /// recipes make no promise about the layout in the bitstream.
    pub fn hevc_parallelism(self) -> Option<HevcParallelism> {
        self.validate_with_layout().ok().flatten()
    }

    /// Reserve room for a separate IDR when the closed encoder counts
    /// complete groups of eight predicted pictures between resets.
    pub fn period(self) -> u32 {
        if self.provider == Provider::KvazaarHevcB8 { self.keyint.saturating_sub(1) / 8 * 8 } else { self.keyint }
    }

    /// Samples in one chroma plane of the full input, before AV1 scaling.
    pub fn chroma_samples(self) -> usize {
        (self.width.div_ceil(2) as usize).saturating_mul(self.height.div_ceil(2) as usize)
    }

    // Validated dimensions are even for both semiplanar formats.
    fn plane_bytes(self) -> [usize; 3] {
        let n = self.width as usize * self.height as usize;
        match self.provider.surface_depth() {
            Some(10) => [2 * n, n, 0],
            Some(_) => [n, n / 2, 0],
            None if matches!(self.provider, Provider::SvtAv1Tier { color, .. } if color != SvtColor::Rec709) => [2 * n, n / 2, n / 2],
            None => [n, self.chroma_samples(), self.chroma_samples()],
        }
    }

    /// Progressive opaque limited-range 4:2:0. Only tiered SVT can select BT.2020.
    pub fn validate(self) -> io::Result<()> {
        self.validate_with_layout().map(|_| ())
    }

    fn validate_with_layout(self) -> io::Result<Option<HevcParallelism>> {
        if !(64..=4096).contains(&self.width) || !(64..=2160).contains(&self.height) {
            return Err(invalid("expected I420 dimensions in 64..4096 by 64..2160"));
        }
        if let Provider::AomAv1Superres(denom) = self.provider {
            if !(9..=16).contains(&denom) {
                return Err(invalid("expected a fixed AV1 denominator in 9..16"));
            }
        } else if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(invalid("this recipe requires even I420 dimensions"));
        }
        if !(1..=1001).contains(&self.fps_den) || !(self.fps_den..=120 * self.fps_den).contains(&self.fps_num) {
            return Err(invalid("expected 1..120 fps with denominator 1..1001"));
        }
        if !(1..=10_000_000).contains(&self.frames) {
            return Err(invalid("expected 1..10000000 frames"));
        }
        if let Some((_, crf)) = self.offline_svt() {
            if self.svt_ram_limit() == 0 {
                return Err(invalid("insufficient RAM budget for tiered SVT"));
            }
            if !(1..=63).contains(&crf) || self.target_kbps != 0 || self.frames < 33 || self.keyint < 33 {
                return Err(invalid("offline SVT requires CRF 1..63, no bitrate, and at least 33 frames per trial"));
            }
        } else if let Some(qp) = self.provider.fixed_qp() {
            if self.target_kbps != 0 || qp > 51 || self.keyint != 1 {
                return Err(invalid("fixed HEVC needs QP 0..51, no bitrate and all IDRs"));
            }
        } else if !(50..=100_000).contains(&self.target_kbps) {
            return Err(invalid("expected a target of 50..100000 decimal kbps"));
        }
        if !(1..=100_000).contains(&self.keyint) {
            return Err(invalid("expected a key picture every 1..100000 frames"));
        }
        if self.provider == Provider::KvazaarHevcIntra && self.keyint != 1 {
            return Err(invalid("all-intra HEVC requires a key frame interval of one"));
        }
        if self.period() == 0 {
            return Err(invalid("closed B groups require room for an IDR and eight pictures"));
        }
        if !(1..=64).contains(&self.threads) {
            return Err(invalid("expected 1..64 encoder threads"));
        }
        let layout = match self.provider {
            Provider::KvazaarHevcWpp => {
                let workers = self.wavefront_workers(false);
                (workers >= 2).then_some(HevcParallelism::Wavefront { workers })
            }
            // Largest budgeted grid averaging at least 512×256 pixels per tile.
            Provider::KvazaarHevcTiles => [(4, 2), (2, 2), (2, 1)]
                .into_iter()
                .find(|&(x, y)| self.threads >= x * y && self.width >= 512 * x && self.height >= 256 * y)
                .map(|(columns, rows)| HevcParallelism::Tiles { columns, rows }),
            _ => return Ok(None),
        };
        layout.map(Some).ok_or_else(|| invalid("not enough workers or picture area for the requested HEVC parallelism"))
    }
}

/// Supplied by trusted host configuration, never by a project or a media file.
pub struct Install<'a> {
    pub executable: &'a Path,
    pub expected_sha256: [u8; 32],
}

/// Basenames shared by managed discovery and the two independent protocols.
pub const SVT_SIDECAR: &str = "effectcraft-svt";
pub const FFMPEG_SIDECAR: &str = "effectcraft-ffmpeg";

/// Verify the separately installed shared-memory sidecar just like the CLI
/// encoders. The caller launches the returned descriptor, never the pathname.
pub fn pinned_svt_sidecar(install: &Install<'_>, sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>) -> io::Result<File> {
    provider::pinned_program(SVT_SIDECAR, install, sha256)
}

/// Pin the FAV1 peer separately from both stock FFmpeg and the SVT1 peer.
pub fn pinned_ffmpeg_sidecar(install: &Install<'_>, sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>) -> io::Result<File> {
    provider::pinned_program(FFMPEG_SIDECAR, install, sha256)
}

/// Pin the operator's separate FFmpeg installation for the Vulkan compute
/// trial. This does not register a provider with the live video protocol.
pub fn pinned_ffmpeg(install: &Install<'_>, sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>) -> io::Result<File> {
    provider::pinned_program("ffmpeg", install, sha256)
}

/// Owned frame storage. For packed FFmpeg requests, y and u hold the
/// byte slices Y and UV and v is empty. PTS units are 1/fps_num seconds.
#[derive(Default)]
pub struct I420 {
    pub pts: u64,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// A tightly packed picture with an owner that can move to the pipe writer.
/// The view must remain identical until ownership returns to the producer.
pub trait InputPicture: Send {
    fn view(&self) -> io::Result<InputView<'_>>;
}

pub struct InputView<'a> {
    pub pts: u64,
    pub planes: [&'a [u8]; 3],
}

impl InputPicture for I420 {
    fn view(&self) -> io::Result<InputView<'_>> {
        Ok(InputView { pts: self.pts, planes: [&self.y, &self.u, &self.v] })
    }
}

impl InputView<'_> {
    fn validate(&self, request: Request, index: u32) -> io::Result<()> {
        if self.pts != u64::from(index) * u64::from(request.fps_den) {
            return Err(invalid("input PTS off the zero-based frame grid"));
        }
        if self.planes.map(<[u8]>::len) != request.plane_bytes() {
            return Err(invalid("incorrect plane lengths for encoder input format"));
        }
        Ok(())
    }
}

/// A syntax observation only. Random access still needs independent validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    Av1ShownKey,
    Av1ShownInter,
    HevcIdr,
    HevcTrail,
}

#[derive(Debug)]
pub struct Packet {
    /// Zero-based output ordinal. HEVC Annex B has no container timestamps.
    pub index: u32,
    /// Output ordinal on the frame grid in 1/fps_num seconds. For B groups
    /// this is neither PTS nor DTS. Recover presentation order from HEVC POC.
    pub grid_pts: u64,
    pub picture: Picture,
    /// AV1 low-overhead OBUs without IVF framing, or HEVC Annex B including AUD.
    pub bytes: Vec<u8>,
}

/// Transport receipt. Child-reported controls do not establish decoded quality.
#[derive(Debug)]
pub struct DrainReceipt {
    pub requested: Request,
    pub executable_sha256: [u8; 32],
    pub argv: Vec<String>,
    /// Sanitized child-reported settings, distinct from requested argv.
    pub reported_settings: Option<String>,
    pub frames_written: u32,
    pub input_bytes: u64,
    pub ring: Option<RingUsage>,
    /// Writer starts observed when the parser completed the first packet.
    /// Includes scheduling and pipe buffering, not a codec delay readback.
    pub starts_at_first_packet: u32,
    pub packets: u32,
    pub payload_bytes: u64,
    pub peak_outstanding: u32,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

/// Launch a single pinned ELF and stream exactly `request.frames` pictures.
/// Supply the host's SHA-256 implementation over the entire open file. Both
/// callbacks run on the caller thread and must return promptly. Stage packets
/// provisionally. Even a good drain does not establish mux eligibility.
pub fn encode(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    mut source: impl FnMut(u32) -> io::Result<I420>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    encode_recycling(
        request,
        install,
        sha256,
        cancelled,
        |index, previous| {
            drop(previous);
            source(index)
        },
        consume,
    )
}

/// Like [encode], but the source receives the previous picture once the
/// writer has finished with all three planes. The first one is empty.
/// Reuse the allocation or return it to a producer. A returned buffer
/// says nothing about packet availability or output validity.
pub fn encode_recycling(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    source: impl FnMut(u32, I420) -> io::Result<I420>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    encode_pictures(request, install, sha256, cancelled, source, consume)
}

/// As [encode_recycling], allowing an immutable shared picture in the same
/// writer slot. The initial credit contains a default, unfilled picture.
pub fn encode_pictures<F: InputPicture + Default>(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    mut source: impl FnMut(u32, F) -> io::Result<F>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    request.validate()?;
    run(
        request,
        install,
        sha256,
        cancelled,
        ring::Slots::owned(),
        |index, frame| {
            *frame = source(index, std::mem::take(frame))?;
            Ok(())
        },
        consume,
    )
}

fn run<F: InputPicture>(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    slots: ring::Slots<F>,
    fill: impl FnMut(u32, &mut F) -> io::Result<()>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    process::check_cancel(cancelled)?;
    let binary = provider::pinned(request.provider, &install, sha256)?;
    process::check_cancel(cancelled)?;
    let mut receipt = DrainReceipt::new(request, install.expected_sha256, slots.usage);
    process::stream(&binary, &mut receipt, cancelled, slots.free, fill, consume)?;
    process::check_cancel(cancelled)?;
    receipt.validate(request, install.expected_sha256)?;
    Ok(receipt)
}

impl DrainReceipt {
    /// Cross-check the writer, packet reader and settings reader against
    /// the admitted request before any provisional output can be published.
    fn validate(&self, request: Request, pin: [u8; 32]) -> io::Result<()> {
        let frames = request.frames;
        let bytes = request.plane_bytes().into_iter().sum::<usize>() as u64;
        let offline = request.offline_svt().is_some();
        let limit = if offline { process::WINDOW - 1 } else { process::WINDOW };
        let ring_ok = self.ring.as_ref().is_none_or(|ring| {
            let slots = frames.min(2);
            ring.slots == slots as usize && ring.reuses == frames - slots && ring.capacity_bytes as u64 >= bytes * u64::from(slots)
        });
        if self.requested != request
            || self.executable_sha256 != pin
            || self.frames_written != frames
            || self.packets != frames
            || self.input_bytes != bytes * u64::from(frames)
            || self.payload_bytes < u64::from(frames)
            || !(1..=limit.min(frames)).contains(&self.peak_outstanding)
            || !(1..=self.peak_outstanding).contains(&self.starts_at_first_packet)
            || self.reported_settings.is_some() != offline
            || !ring_ok
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "inconsistent software encoder drain receipt"));
        }
        Ok(())
    }

    fn new(request: Request, digest: [u8; 32], ring: Option<RingUsage>) -> Self {
        Self {
            requested: request,
            executable_sha256: digest,
            argv: request.argv(),
            reported_settings: None,
            frames_written: 0,
            input_bytes: 0,
            ring,
            starts_at_first_packet: 0,
            packets: 0,
            payload_bytes: 0,
            peak_outstanding: 0,
        }
    }
}

#[cfg(test)]
mod drain_tests {
    use super::*;

    #[test]
    fn receipt_rejects_short_writes_wrong_depth_lost_credits_and_missing_settings() {
        let request = Request {
            provider: Provider::FfmpegX265P010,
            width: 64,
            height: 64,
            frames: 60,
            fps_num: 30,
            fps_den: 1,
            keyint: 30,
            threads: 2,
            target_kbps: 500,
        };
        let mut receipt = DrainReceipt::new(request, [5; 32], None);
        receipt.frames_written = 60;
        receipt.input_bytes = 60 * 64 * 64 * 3;
        receipt.packets = 60;
        receipt.payload_bytes = 6000;
        receipt.starts_at_first_packet = 2;
        receipt.peak_outstanding = 3;
        assert!(receipt.validate(request, [5; 32]).is_ok());
        assert!(receipt.validate(request, [4; 32]).is_err());
        receipt.frames_written -= 1;
        assert!(receipt.validate(request, [5; 32]).is_err());
        receipt.frames_written += 1;
        receipt.input_bytes /= 2;
        assert!(receipt.validate(request, [5; 32]).is_err());
        let quality = Request { provider: Provider::SvtAv1Offline(19), target_kbps: 0, keyint: 60, ..request };
        receipt.requested = quality;
        assert!(receipt.validate(quality, [5; 32]).is_err());
        receipt.reported_settings = Some("confirmed".into());
        receipt.ring = Some(RingUsage { slots: 2, capacity_bytes: 12288, reuses: 58 });
        assert!(receipt.validate(quality, [5; 32]).is_ok());
        receipt.ring.as_mut().unwrap().reuses -= 1;
        assert!(receipt.validate(quality, [5; 32]).is_err());
        receipt.ring = None;
        receipt.peak_outstanding = process::WINDOW;
        assert!(receipt.validate(quality, [5; 32]).is_err());
    }
}
