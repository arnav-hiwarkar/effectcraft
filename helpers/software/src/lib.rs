//! Native Linux trial. The installed encoder itself is the isolated child.
//! No provider discovery, export policy, fallback, muxing or publication here.
#![cfg(target_os = "linux")]

mod packets;
mod process;
mod provider;
mod ring;

pub use ring::{CapabilityReceipt, PlanesMut, RingUsage, encode_into, probe};

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Each variant selects a fixed CLI recipe. No free-form arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    SvtAv1P10,
    AomAv1Realtime8,
    KvazaarHevcFast,
    /// Closed random-access groups. Only a POC-aware consumer can mux these.
    KvazaarHevcB8,
}

impl Provider {
    pub fn is_hevc(self) -> bool {
        matches!(self, Self::KvazaarHevcFast | Self::KvazaarHevcB8)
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
    pub target_kbps: u32,
    /// The most frames from one key picture to the next.
    pub keyint: u32,
    /// Worker threads the encoder may start, where its CLI takes a number.
    pub threads: u32,
}

impl Request {
    /// Reserve room for a separate IDR when the closed encoder counts
    /// complete groups of eight predicted pictures between resets.
    pub fn period(self) -> u32 {
        if self.provider == Provider::KvazaarHevcB8 {
            self.keyint.saturating_sub(1) / 8 * 8
        } else {
            self.keyint
        }
    }

    /// Only progressive, opaque, limited-range BT.709 I420 is representable.
    pub fn validate(self) -> io::Result<()> {
        if !(64..=4096).contains(&self.width)
            || !(64..=2160).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err(invalid("expected even I420 dimensions in 64..4096 by 64..2160"));
        }
        if !(1..=1001).contains(&self.fps_den)
            || !(self.fps_den..=120 * self.fps_den).contains(&self.fps_num)
        {
            return Err(invalid("expected 1..120 fps with denominator 1..1001"));
        }
        if !(1..=10_000_000).contains(&self.frames) {
            return Err(invalid("expected 1..10000000 frames"));
        }
        if !(50..=100_000).contains(&self.target_kbps) {
            return Err(invalid("expected a target of 50..100000 decimal kbps"));
        }
        if !(1..=100_000).contains(&self.keyint) {
            return Err(invalid("expected a key picture every 1..100000 frames"));
        }
        if self.period() == 0 {
            return Err(invalid("closed B groups require room for an IDR and eight pictures"));
        }
        if !(1..=64).contains(&self.threads) {
            return Err(invalid("expected 1..64 encoder threads"));
        }
        Ok(())
    }
}

/// Supplied by trusted host configuration, never by a project or a media file.
pub struct Install<'a> {
    pub executable: &'a Path,
    pub expected_sha256: [u8; 32],
}

/// Verify the separately installed shared-memory sidecar just like the CLI
/// encoders. The caller launches the returned descriptor, never the pathname.
pub fn pinned_svt_sidecar(
    install: &Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
) -> io::Result<File> {
    provider::pinned_program("effectcraft-svt", install, sha256)
}

/// One owned, tightly packed 8-bit frame. PTS units are 1/fps_num seconds.
#[derive(Default)]
pub struct I420 {
    pub pts: u64,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl I420 {
    fn validate(&self, request: Request, index: u32) -> io::Result<()> {
        let pixels = (request.width * request.height) as usize;
        if self.pts != u64::from(index) * u64::from(request.fps_den) {
            return Err(invalid("input PTS off the zero-based frame grid"));
        }
        if (self.y.len(), self.u.len(), self.v.len()) != (pixels, pixels / 4, pixels / 4) {
            return Err(invalid("incorrect I420 plane lengths"));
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

/// Proof of transport completion only. No effective settings or quality claim.
#[derive(Debug)]
pub struct DrainReceipt {
    pub requested: Request,
    pub executable_sha256: [u8; 32],
    pub argv: Vec<String>,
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
    request.validate()?;
    run(
        request,
        install,
        sha256,
        cancelled,
        ring::Slots::owned(),
        |index, frame| {
            *frame = source(index)?;
            Ok(())
        },
        consume,
    )
}

fn run(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    slots: ring::Slots,
    fill: impl FnMut(u32, &mut I420) -> io::Result<()>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    process::check_cancel(cancelled)?;
    let binary = provider::pinned(request.provider, &install, sha256)?;
    process::check_cancel(cancelled)?;
    let mut receipt = DrainReceipt::new(request, install.expected_sha256, slots.usage);
    process::stream(&binary, &mut receipt, cancelled, slots.free, fill, consume)?;
    process::check_cancel(cancelled)?;
    Ok(receipt)
}

impl DrainReceipt {
    fn new(request: Request, digest: [u8; 32], ring: Option<RingUsage>) -> Self {
        Self {
            requested: request,
            executable_sha256: digest,
            argv: request.argv(),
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
