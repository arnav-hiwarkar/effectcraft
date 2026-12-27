//! Independent, bitrate-controlled shots. No sharing with the continuous
//! rate history or the constant-quality disk cache.
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_export::{ExportError, HardwarePacket, HardwareRequest};
use effectcraft_software::{I420, Install, Provider, Request, encode_recycling};
use sha2::{Digest, Sha256};

use super::{Samples, Software, digest};

/// Tight successive pictures in one immutable, limited BT.709 shot.
#[derive(Clone, Copy)]
pub enum ShotInput<'a> {
    I420(&'a [u8]),
    Nv12(&'a [u8]),
    P010Le(&'a [u8]),
}

struct Shot {
    source: [u8; 32],
    packets: Vec<HardwarePacket>,
    charged: usize,
}

/// A complete group with local PTS/DTS. Add the placement only at the
/// destination. Borrowing prevents eviction during a mux write.
pub struct LinkedShot<'a> {
    pub config: &'a [u8],
    pub packets: &'a [HardwarePacket],
    pub reused: bool,
    pub source_sha256: [u8; 32],
}

/// One operator-approved installation, runtime and encoding policy per
/// instance. Destroy it when the approved libraries or build flags change.
pub struct HelperLinker {
    software: Software,
    pin: [u8; 32],
    template: HardwareRequest,
    request: Request,
    budget: usize,
    used: usize,
    config: Option<Vec<u8>>,
    cache: VecDeque<Shot>,
}

fn running(stop: &AtomicBool) -> Result<(), ExportError> {
    if stop.load(Ordering::Relaxed) { Err(ExportError::Cancelled) } else { Ok(()) }
}

impl HelperLinker {
    /// The template fixes codec, dimensions, clock, key limit and bitrate.
    /// Only the frame count varies per shot. Budget covers retained sample
    /// storage. A miss also needs temporary encoder and drain space.
    pub fn new(api: &str, program: &str, template: HardwareRequest, budget: usize) -> Result<Self, String> {
        let software = Software::parse(api, program).ok_or("unknown software recipe")??;
        let pin = software.pin.ok_or("closed shots require an executable pin")?;
        let request = software.request(&template)?;
        if software.shared.is_some()
            || !matches!(
                request.provider,
                Provider::FfmpegAomRealtime8
                    | Provider::FfmpegX265Nv12
                    | Provider::FfmpegX265P010
                    | Provider::AomAv1Good6
                    | Provider::KvazaarHevcFast
                    | Provider::SvtAv1P10
            )
            || template.quality.is_some()
            || budget == 0
        {
            return Err("expected a pinned low-delay pipe recipe, bitrate and nonzero cache budget".into());
        }
        Ok(Self { software, pin, template, request, budget, used: 0, config: None, cache: VecDeque::new() })
    }

    /// The caller supplies a complete editorial shot. Absolute placement
    /// never enters the encoder or the source hash. On error no samples
    /// escape and the caller retains its previous complete boundary.
    pub fn link(&mut self, frames: u32, input: ShotInput<'_>, stop: &AtomicBool) -> Result<LinkedShot<'_>, ExportError> {
        running(stop)?;
        let request = Request { frames, ..self.request };
        let pixels = (request.width * request.height) as usize;
        let (raw, stride) = match (request.provider.surface_depth(), input) {
            (None, ShotInput::I420(bytes)) | (Some(8), ShotInput::Nv12(bytes)) => (bytes, pixels * 3 / 2),
            (Some(10), ShotInput::P010Le(bytes)) => (bytes, pixels * 3),
            _ => return Err(ExportError::Unsupported("shot layout differs from the pinned recipe".into())),
        };
        if !(1..=request.keyint).contains(&frames) || stride.checked_mul(frames as usize) != Some(raw.len()) {
            return Err(ExportError::Unsupported("incomplete shot or longer than the keyframe limit".into()));
        }
        let mut hash = Sha256::new();
        for picture in raw.chunks_exact(stride) {
            running(stop)?;
            if request.provider.surface_depth() == Some(10) && picture.as_chunks::<2>().0.iter().any(|word| word[0] & 63 != 0) {
                return Err(ExportError::Encode("unaligned P010 code".into()));
            }
            hash.update(picture);
        }
        let source: [u8; 32] = hash.finalize().into();
        running(stop)?;
        let hit = self.cache.iter().position(|s| s.source == source && s.packets.len() == frames as usize);
        if let Some(index) = hit {
            let shot = self.cache.remove(index).ok_or_else(|| ExportError::Encode("missing cached shot".into()))?;
            self.cache.push_front(shot);
        } else {
            let install = Install { executable: &self.software.program, expected_sha256: self.pin };
            let movie = HardwareRequest { frames: u64::from(frames), ..self.template };
            let (config, shot) = encode(request, movie, install, raw, source, self.budget, stop)?;
            running(stop)?;
            if self.config.as_ref().is_some_and(|prior| prior != &config) {
                return Err(ExportError::Encode("codec configuration changed at an editorial cut".into()));
            }
            self.config.get_or_insert(config);
            while self.used > self.budget - shot.charged || self.cache.len() >= 1024 {
                let old = self.cache.pop_back().ok_or_else(|| ExportError::Encode("invalid shot cache accounting".into()))?;
                self.used -= old.charged;
            }
            self.used += shot.charged;
            self.cache.push_front(shot);
        }
        let shot = self.cache.front().ok_or_else(|| ExportError::Encode("missing drained shot".into()))?;
        let config = self.config.as_deref().ok_or_else(|| ExportError::Encode("missing shot configuration".into()))?;
        Ok(LinkedShot { config, packets: &shot.packets, reused: hit.is_some(), source_sha256: source })
    }
}

fn encode(
    request: Request,
    movie: HardwareRequest,
    install: Install<'_>,
    raw: &[u8],
    source: [u8; 32],
    budget: usize,
    stop: &AtomicBool,
) -> Result<(Vec<u8>, Shot), ExportError> {
    let pixels = (request.width * request.height) as usize;
    let stride = raw.len() / request.frames as usize;
    if request.frames as usize > budget / size_of::<HardwarePacket>() {
        return Err(ExportError::Unsupported("shot packet index exceeds budget".into()));
    }
    let mut packets = Vec::with_capacity(request.frames as usize);
    let mut charged = packets.capacity() * size_of::<HardwarePacket>();
    let mut samples = Samples::new(request.provider);
    let mut config = None;
    let result = encode_recycling(
        request,
        install,
        digest,
        stop,
        |index, mut frame: I420| {
            let start = index as usize * stride;
            let bytes = &raw[start..start + stride];
            let y = if request.provider.surface_depth() == Some(10) { pixels * 2 } else { pixels };
            let u = if request.provider.surface_depth().is_some() { stride } else { y + pixels / 4 };
            frame.pts = u64::from(index) * u64::from(request.fps_den);
            frame.y.clear();
            frame.u.clear();
            frame.v.clear();
            frame.y.extend_from_slice(&bytes[..y]);
            frame.u.extend_from_slice(&bytes[y..u]);
            frame.v.extend_from_slice(&bytes[u..]);
            Ok(frame)
        },
        |packet| {
            let (data, key) = samples.live(packet.bytes).map_err(io::Error::other)?;
            if packets.is_empty() {
                config = Some(samples.configuration(std::iter::once(data.as_slice()), &movie).map_err(io::Error::other)?.0);
            }
            charged = charged.checked_add(data.capacity()).filter(|&n| n <= budget).ok_or_else(|| io::Error::other("shot exceeds packet budget"))?;
            let at = i64::try_from(packet.grid_pts).map_err(io::Error::other)?;
            packets.push(HardwarePacket { data, pts: at, dts: at, key });
            Ok(())
        },
    );
    running(stop)?;
    result.map_err(|e| ExportError::Encode(e.to_string()))?;
    let config = config.ok_or_else(|| ExportError::Encode("missing first picture".into()))?;
    movie.closed_shot_entry(&config, &packets).map_err(ExportError::Encode)?;
    Ok((config, Shot { source, packets, charged }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_export::HardwareCodec;

    #[test]
    fn a_chroma_edit_cannot_hit_or_poison_a_drained_shot() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("ffmpeg");
        let movie = HardwareRequest {
            codec: HardwareCodec::Hevc,
            width: 64,
            height: 64,
            bit_depth: 8,
            quality: None,
            frames: 3,
            rate: [30000, 1001],
            bitrate_kbps: 1000,
            keyint: 3,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let api = format!("ffmpeg-x265@sha256:{}", "ab".repeat(32));
        let mut linker = HelperLinker::new(&api, missing.to_str().unwrap(), movie, 1 << 20).unwrap();
        let stopped = AtomicBool::new(false);
        let mut raw = vec![128u8; 6144];
        // Synthetic cache state isolates lookup from the unavailable encoder.
        linker.config = Some(vec![1]);
        linker.cache.push_front(Shot {
            source: Sha256::digest(&raw).into(),
            packets: vec![HardwarePacket { data: vec![1], key: true, pts: 0, dts: 0 }],
            charged: 1,
        });
        linker.used = 1;
        assert!(linker.link(1, ShotInput::Nv12(&raw), &stopped).unwrap().reused);
        *raw.last_mut().unwrap() ^= 1;
        assert!(linker.link(1, ShotInput::Nv12(&raw), &stopped).is_err());
        *raw.last_mut().unwrap() ^= 1;
        assert!(linker.link(1, ShotInput::I420(&raw), &stopped).is_err());
        assert!(linker.link(2, ShotInput::Nv12(&raw), &stopped).is_err());
        assert!(linker.link(1, ShotInput::Nv12(&raw), &stopped).unwrap().reused);
        stopped.store(true, Ordering::Relaxed);
        assert!(matches!(linker.link(1, ShotInput::Nv12(&raw), &stopped), Err(ExportError::Cancelled)));
    }
}
