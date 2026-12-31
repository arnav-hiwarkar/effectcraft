//! Independent bitrate or offline AV1 quality shots. No sharing with the continuous
//! rate history or the constant-quality disk cache.
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_export::{ExportError, HardwarePacket, HardwareRequest};
use effectcraft_software::{InputPicture, InputView, Install, Provider, Request, SvtColor, SvtTier, encode_pictures};
use sha2::{Digest, Sha256};

use super::{Limits, Samples, Software};

/// Tight successive pictures in one immutable, limited BT.709 shot.
#[derive(Clone, Copy)]
pub enum ShotInput<'a> {
    I420(&'a [u8]),
    Nv12(&'a [u8]),
    P010Le(&'a [u8]),
}

/// Verified input tied to an immutable borrow, never to an address or
/// caller-supplied hash. Keep this alongside the rendered source to
/// relink at another placement without scanning the pixels again.
pub struct PreparedShot<'a> {
    raw: &'a [u8],
    source: [u8; 32],
    key: [u8; 32],
    request: Request,
    quality: Option<u8>,
    pin: [u8; 32],
}

#[derive(Default)]
struct Picture<'a> {
    pts: u64,
    planes: [&'a [u8]; 3],
}

impl InputPicture for Picture<'_> {
    fn view(&self) -> io::Result<InputView<'_>> {
        Ok(InputView { pts: self.pts, planes: self.planes })
    }
}

impl<'a> PreparedShot<'a> {
    fn picture(&self, index: u32) -> io::Result<Picture<'a>> {
        if index >= self.request.frames {
            return Err(io::Error::other("picture outside prepared shot"));
        }
        let stride = self.raw.len() / self.request.frames as usize;
        let start = index as usize * stride;
        let pixels = (self.request.width * self.request.height) as usize;
        let depth = self.request.provider.surface_depth();
        let y = if depth == Some(10) { pixels * 2 } else { pixels };
        let u = if depth.is_some() { stride } else { y + pixels / 4 };
        let bytes = &self.raw[start..start + stride];
        Ok(Picture { pts: u64::from(index) * u64::from(self.request.fps_den), planes: [&bytes[..y], &bytes[y..u], &bytes[u..]] })
    }
}

struct Shot {
    key: [u8; 32],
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
    /// The template fixes codec, dimensions, clock, key limit and rate policy.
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
                    | Provider::SvtAv1Offline(_)
            )
            || template.quality.is_some() != matches!(request.provider, Provider::SvtAv1Offline(_))
            || budget == 0
        {
            return Err("expected a supported pinned pipe recipe with matching rate policy and nonzero cache budget".into());
        }
        Ok(Self { software, pin, template, request, budget, used: 0, config: None, cache: VecDeque::new() })
    }

    /// Opt in only on the pinned offline path. The existing shot validator
    /// admits 8-bit Rec.709 only. Never silently replace a different CRF.
    pub fn new_svt_tier(api: &str, program: &str, template: HardwareRequest, budget: usize, tier: SvtTier, ram_bytes: u64) -> Result<Self, String> {
        let mut linker = Self::new(api, program, template, budget)?;
        let color = SvtColor::Rec709;
        let (_, crf) = tier.controls(template.width, template.height, color);
        if linker.request.provider != Provider::SvtAv1Offline(crf) {
            return Err("expected pinned offline SVT and quality matching the requested tier".into());
        }
        linker.request.provider = Provider::SvtAv1Tier { tier, color, ram_bytes };
        linker.request.validate().map_err(|e| e.to_string())?;
        Ok(linker)
    }

    /// The caller supplies a complete editorial shot. Absolute placement
    /// never enters the encoder or the source hash. On error no samples
    /// escape and the caller retains its previous complete boundary.
    pub fn link(&mut self, frames: u32, input: ShotInput<'_>, stop: &AtomicBool) -> Result<LinkedShot<'_>, ExportError> {
        let prepared = self.prepare(frames, input, stop)?;
        self.link_prepared(&prepared, stop)
    }

    /// Validate and hash once. The source cannot be edited or released
    /// while a prepared shot referring to it remains in use.
    pub fn prepare<'a>(&self, frames: u32, input: ShotInput<'a>, stop: &AtomicBool) -> Result<PreparedShot<'a>, ExportError> {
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
        if request.offline_svt().is_some() && (frames < 33 || u64::from(frames) * u64::from(request.fps_den) < u64::from(request.fps_num)) {
            return Err(ExportError::Unsupported("group short editorial shots before offline AV1 encoding".into()));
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
        let key = match request.svt_recipe_key(self.pin) {
            Some(recipe) => Sha256::new().chain_update(recipe).chain_update(source).finalize().into(),
            None => source,
        };
        Ok(PreparedShot { raw, source, key, request, quality: self.template.quality, pin: self.pin })
    }

    /// Accept only the original provider, executable and encoding parameters.
    /// A miss still drains a fresh session from the original borrowed source.
    pub fn link_prepared(&mut self, prepared: &PreparedShot<'_>, stop: &AtomicBool) -> Result<LinkedShot<'_>, ExportError> {
        running(stop)?;
        let frames = prepared.request.frames;
        if prepared.pin != self.pin || prepared.quality != self.template.quality || prepared.request != (Request { frames, ..self.request }) {
            return Err(ExportError::Unsupported("prepared shot belongs to different helper settings".into()));
        }
        let source = prepared.source;
        let hit = self.cache.iter().position(|s| s.key == prepared.key && s.packets.len() == frames as usize);
        if let Some(index) = hit {
            if index != 0 {
                let shot = self.cache.remove(index).ok_or_else(|| ExportError::Encode("missing cached shot".into()))?;
                self.cache.push_front(shot);
            }
        } else {
            let install = Install { executable: &self.software.program, expected_sha256: self.pin };
            let movie = HardwareRequest { frames: u64::from(frames), ..self.template };
            let (config, shot) = encode(prepared, movie, install, self.budget, stop)?;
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

fn encode(prepared: &PreparedShot<'_>, movie: HardwareRequest, install: Install<'_>, budget: usize, stop: &AtomicBool) -> Result<(Vec<u8>, Shot), ExportError> {
    let request = prepared.request;
    if request.frames as usize > budget / size_of::<HardwarePacket>() {
        return Err(ExportError::Unsupported("shot packet index exceeds budget".into()));
    }
    let mut packets = Vec::with_capacity(request.frames as usize);
    let mut charged = packets.capacity() * size_of::<HardwarePacket>();
    let mut samples = Samples::new(request.provider);
    let mut config = None;
    let offline = request.offline_svt().is_some();
    let result = encode_pictures(
        request,
        install,
        |file| Limits { stop: Some(stop), by: None }.fingerprint(file),
        stop,
        |index, _| prepared.picture(index),
        |packet| {
            let at = i64::try_from(packet.grid_pts).map_err(io::Error::other)?;
            let (data, key) = if offline { super::offline_sample(packet) } else { samples.live(packet.bytes).map_err(io::Error::other)? };
            if packets.is_empty() {
                config = Some(samples.configuration(std::iter::once(data.as_slice()), &movie).map_err(io::Error::other)?.0);
            }
            charged = charged.checked_add(data.capacity()).filter(|&n| n <= budget).ok_or_else(|| io::Error::other("shot exceeds packet budget"))?;
            packets.push(HardwarePacket { data, pts: at, dts: at, key });
            Ok(())
        },
    );
    running(stop)?;
    result.map_err(|e| ExportError::Encode(e.to_string()))?;
    let config = config.ok_or_else(|| ExportError::Encode("missing first picture".into()))?;
    if offline { movie.offline_shot_entry(&config, &packets) } else { movie.closed_shot_entry(&config, &packets) }.map_err(ExportError::Encode)?;
    Ok((config, Shot { key: prepared.key, packets, charged }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_export::HardwareCodec;

    fn template() -> HardwareRequest {
        HardwareRequest {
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
        }
    }

    #[test]
    fn offline_preparations_bind_quality_even_when_crf_rounds_to_the_same_value() {
        let movie = HardwareRequest { codec: HardwareCodec::Av1, quality: Some(70), frames: 90, keyint: 60, ..template() };
        let api = format!("svt-av1-offline@sha256:{}", "ab".repeat(32));
        let open = |r| HelperLinker::new(&api, "/opt/SvtAv1EncApp", r, 1 << 20).unwrap();
        let linker = open(movie);
        let raw = vec![128; 6144 * 33];
        let stop = AtomicBool::new(false);
        assert!(linker.prepare(32, ShotInput::I420(&raw[..6144 * 32]), &stop).is_err());
        let prepared = linker.prepare(33, ShotInput::I420(&raw), &stop).unwrap();
        let changed = HardwareRequest { quality: Some(71), ..movie };
        assert_eq!(changed.offline_av1_crf(), movie.offline_av1_crf());
        assert!(matches!(open(changed).link_prepared(&prepared, &stop), Err(ExportError::Unsupported(_))));
    }

    #[test]
    fn tiered_shots_cannot_cross_the_legacy_cache_boundary_even_at_equal_crf() {
        let movie = HardwareRequest { codec: HardwareCodec::Av1, quality: Some(55), frames: 90, keyint: 60, ..template() };
        let api = format!("svt-av1-offline@sha256:{}", "ab".repeat(32));
        let open = |tier| HelperLinker::new_svt_tier(&api, "/opt/SvtAv1EncApp", movie, 1 << 20, tier, 8 << 30);
        assert!(open(SvtTier::Fast).is_err());
        let mut tiered = open(SvtTier::Balanced).unwrap();
        let legacy = HelperLinker::new(&api, "/opt/SvtAv1EncApp", movie, 1 << 20).unwrap();
        let raw = vec![128; 6144 * 33];
        let stop = AtomicBool::new(false);
        let prepared = legacy.prepare(33, ShotInput::I420(&raw), &stop).unwrap();
        let trial = tiered.prepare(33, ShotInput::I420(&raw), &stop).unwrap();
        assert_eq!(trial.source, prepared.source);
        assert_ne!(trial.key, prepared.key);
        assert!(matches!(tiered.link_prepared(&prepared, &stop), Err(ExportError::Unsupported(_))));
    }

    #[test]
    fn a_chroma_edit_cannot_hit_or_poison_a_drained_shot() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("ffmpeg");
        let movie = template();
        let api = format!("ffmpeg-x265@sha256:{}", "ab".repeat(32));
        let mut linker = HelperLinker::new(&api, missing.to_str().unwrap(), movie, 1 << 20).unwrap();
        let stopped = AtomicBool::new(false);
        let mut raw = vec![128u8; 6144];
        // Synthetic cache state isolates lookup from the unavailable encoder.
        linker.config = Some(vec![1]);
        linker.cache.push_front(Shot {
            key: Sha256::digest(&raw).into(),
            packets: vec![HardwarePacket { data: vec![1], key: true, pts: 0, dts: 0 }],
            charged: 1,
        });
        linker.used = 1;
        let prepared = linker.prepare(1, ShotInput::Nv12(&raw), &stopped).unwrap();
        for _ in 0..2 {
            assert!(linker.link_prepared(&prepared, &stopped).unwrap().reused);
        }
        for changed in [
            HardwareRequest { rate: [30, 1], ..movie },
            HardwareRequest { bitrate_kbps: 999, ..movie },
            HardwareRequest { keyint: 2, ..movie },
            HardwareRequest { height: 66, ..movie },
        ] {
            let mut other = HelperLinker::new(&api, missing.to_str().unwrap(), changed, 1 << 20).unwrap();
            assert!(matches!(other.link_prepared(&prepared, &stopped), Err(ExportError::Unsupported(_))));
        }
        let other_api = format!("ffmpeg-x265@sha256:{}", "cd".repeat(32));
        let mut other = HelperLinker::new(&other_api, missing.to_str().unwrap(), movie, 1 << 20).unwrap();
        assert!(matches!(other.link_prepared(&prepared, &stopped), Err(ExportError::Unsupported(_))));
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

    #[test]
    fn borrowed_plane_boundaries_and_mutations_cover_every_input_layout() {
        let stopped = AtomicBool::new(false);
        for (name, lengths) in [("kvazaar", [4096, 1024, 1024]), ("ffmpeg-x265", [4096, 2048, 0]), ("ffmpeg-x265-10", [8192, 4096, 0])] {
            fn layout<'a>(name: &str, bytes: &'a [u8]) -> ShotInput<'a> {
                match name {
                    "kvazaar" => ShotInput::I420(bytes),
                    "ffmpeg-x265" => ShotInput::Nv12(bytes),
                    _ => ShotInput::P010Le(bytes),
                }
            }
            let ten = name.ends_with("-10");
            let movie = HardwareRequest { bit_depth: if ten { 10 } else { 8 }, ..template() };
            let api = format!("{name}@sha256:{}", "ab".repeat(32));
            let linker = HelperLinker::new(&api, "/opt/encoder", movie, 1 << 20).unwrap();
            let stride = lengths.iter().sum::<usize>();
            let mut raw = vec![128; stride * 3];
            let original = linker.prepare(3, layout(name, &raw), &stopped).unwrap();
            let expected = original.source;
            let mut offsets = Vec::new();
            for index in 0..3 {
                let picture = original.picture(index).unwrap();
                let mut start = index as usize * stride;
                assert_eq!(picture.pts, u64::from(index) * 1001);
                for (plane, len) in picture.planes.into_iter().zip(lengths) {
                    assert!(std::ptr::eq(plane, &raw[start..start + len]));
                    if len > 0 {
                        offsets.extend([start, start + len - 1]);
                    }
                    start += len;
                }
            }
            assert!(original.picture(3).is_err());
            let mut seed = 17u32;
            for _ in 0..128 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                offsets.push(seed as usize % raw.len());
            }
            for at in offsets {
                let bit = if ten && at % 2 == 0 { 64 } else { 1 };
                raw[at] ^= bit;
                let edited = linker.prepare(3, layout(name, &raw), &stopped).unwrap();
                assert_ne!(edited.source, expected, "{name} at {at}");
                raw[at] ^= bit;
            }
            if ten {
                raw[stride] |= 1;
                assert!(linker.prepare(3, layout(name, &raw), &stopped).is_err());
            }
        }
    }
}
