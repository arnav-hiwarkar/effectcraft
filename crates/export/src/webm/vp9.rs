//! Hold detection local to one closed-GOP worker and one VP9 stream.
//!
//! At craft-video a754ce6, fixed-quality prediction reads only the visible
//! LAST planes and the previous motion map. The profile-0 inter packets are
//! error resilient, with no previous-frame MV prediction or entropy carry.
//! Thus equal inter packets give equal motion maps. If LAST is also unchanged,
//! encoding the same input again gives the same packet AND the same next state.
//! Recheck these assumptions on codec upgrades. Never apply this to rate debt.

pub(super) mod cycles;
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod shared;

use std::sync::Arc;

use craft_video::vp9::{EncodedFrame, EncoderConfig, Vp9Encoder};

use crate::{ExportError, Result};

/// Keep the auxiliary track on the colour clock, but never let the colour
/// controller quantize coverage explicitly requested as lossless.
pub(super) struct Tracks {
    pub color: EncoderConfig,
    pub alpha: Option<EncoderConfig>,
    pub screen: bool,
}

impl Tracks {
    pub(super) fn new(color: EncoderConfig, alpha: bool, lossless_alpha: bool, screen: bool) -> Self {
        let alpha = alpha.then(|| {
            let mut cfg = color.clone();
            if lossless_alpha {
                cfg.quality = 100;
                cfg.target_kbps = None;
            }
            cfg
        });
        let screen = screen && (can_display(&color) || alpha.as_ref().is_some_and(can_display));
        Self { color, alpha, screen }
    }

    pub(super) fn description(&self, codes: &impl std::fmt::Debug) -> Option<String> {
        // Screen workers can independently lose their scratch grant, including
        // when a later fresh range creates new workers. Ordinary inter packets
        // and display-LAST packets cannot share one disk recipe.
        if self.screen {
            return None;
        }
        let mut description = format!("{codes:?}{:?}", self.color);
        if let Some(alpha) = &self.alpha
            && alpha != &self.color
        {
            description.push_str("|lossless-alpha-v1");
        }
        Some(description)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn scratch(&self, reuse: bool) -> usize {
        std::iter::once(&self.color).chain(&self.alpha).filter(|cfg| reuse || (self.screen && can_display(cfg))).filter_map(Lane::scratch).sum()
    }

    pub(super) fn validate(&self, index: u64, color: &EncodedFrame, alpha: Option<&EncodedFrame>) -> Result<()> {
        let key = index.is_multiple_of(u64::from(self.color.keyframe_interval));
        if color.is_empty() || color.key != key || self.alpha.is_some() != alpha.is_some() || alpha.is_some_and(|a| a.is_empty() || a.key != key) {
            return Err(ExportError::Encode("empty or unsynchronised WebM VP9 packet".into()));
        }
        if let Some((cfg, packet)) = self.alpha.as_ref().zip(alpha)
            && cfg.quality == 100
            && cfg.target_kbps.is_none()
            && (packet.q_idx != 0 || packet.filter_level != 0)
        {
            return Err(ExportError::Encode("VP9 coverage was not encoded losslessly".into()));
        }
        Ok(())
    }
}

fn can_display(cfg: &EncoderConfig) -> bool {
    cfg.quality == 100 && cfg.target_kbps.is_none() && cfg.keyframe_interval > 1
}

const PACKET_LIMIT: usize = 64 << 10;
const PREFIX_LIMIT: usize = 4;

type Picture = [Vec<u8>; 3];

/// The key and initial inter packets of a constant GOP. The real encoder
/// stays parked at the end of this prefix during replay. It can resume there
/// because the rest of the GOP was either empty or entirely fixed-point hits.
struct Prefix {
    source: Arc<Picture>,
    packets: Vec<EncodedFrame>,
}

enum Sample {
    Probe { packet: EncodedFrame, last: Picture },
    Stable { packet: EncodedFrame, source: Arc<Picture> },
}

pub(super) struct Lane {
    encoder: Vp9Encoder,
    enabled: bool,
    screen: bool,
    remaining: u32,
    previous_len: usize,
    sample: Option<Sample>,
    prefix: Option<Prefix>,
    hits: u64,
    key_hits: u64,
    submitted: u64,
    rebuilt: u64,
}

impl Lane {
    /// The independent lane can retain a key and initial inter packets
    /// alongside its current candidate. Shared replay has no such prefix.
    fn scratch(cfg: &EncoderConfig) -> Option<usize> {
        Some(Self::probe_scratch(cfg)? + PREFIX_LIMIT * PACKET_LIMIT)
    }

    /// Keep the full picture allowance for growing reconstruction buffers.
    /// A probe stores at most one bounded candidate packet per track.
    fn probe_scratch(cfg: &EncoderConfig) -> Option<usize> {
        let (w, h) = (cfg.width as usize, cfg.height as usize);
        let pixels = w.checked_mul(h)?;
        if pixels == 0 || pixels > 4096 * 2160 || cfg.target_kbps.is_some() || cfg.keyframe_interval == 0 {
            return None;
        }
        let picture = pixels + 2 * w.div_ceil(2) * h.div_ceil(2);
        // Reconstruction collects cropped rows into growing vectors.
        Some(5 * picture + PACKET_LIMIT)
    }

    pub(super) fn new(cfg: &EncoderConfig, reuse: bool, screen: bool) -> Self {
        let screen = screen && can_display(cfg) && Self::scratch(cfg).is_some();
        Self {
            encoder: Vp9Encoder::new(cfg.clone()),
            enabled: screen || (reuse && Self::scratch(cfg).is_some()),
            screen,
            remaining: 0,
            previous_len: 0,
            sample: None,
            prefix: None,
            hits: 0,
            key_hits: 0,
            submitted: 0,
            rebuilt: 0,
        }
    }

    /// Per-worker work counts, including abandoned exports. The muxer can
    /// discard speculative packets, so these are not delivered frame counts.
    pub(super) fn report(&self, track: &str) {
        if self.enabled && (self.submitted != 0 || self.hits != 0) {
            log::debug!(
                target: "effectcraft_export",
                "VP9 worker retired track={track} screen={} direct={} replayed={} replayed_keys={} rebuilt={}",
                self.screen,
                self.submitted,
                self.hits,
                self.key_hits,
                self.rebuilt
            );
        }
    }

    /// CPU RGBA can have changing colour and stationary coverage. Borrow the
    /// saved luma only after comparing every alpha byte, including odd edges.
    pub(super) fn encode_coverage(&mut self, rgba: &[u8], neutral: &[u8]) -> Result<EncodedFrame> {
        let cfg = self.encoder.config();
        let count = (cfg.width as usize).checked_mul(cfg.height as usize).ok_or_else(|| ExportError::Encode("VP9 coverage size overflow".into()))?;
        let pixels = rgba.as_chunks::<4>().0.get(..count).ok_or_else(|| ExportError::Encode("short VP9 coverage input".into()))?;
        let saved = self.prefix.as_ref().map(|prefix| &prefix.source).or(match &self.sample {
            Some(Sample::Stable { source, .. }) => Some(source),
            _ => None,
        });
        if let Some(source) = saved
            && pixels.iter().map(|p| p[3]).eq(source[0].iter().copied())
        {
            let source = Arc::clone(source);
            return self.encode(&source[0], neutral, neutral);
        }
        let y: Vec<_> = pixels.iter().map(|p| p[3]).collect();
        self.encode(&y, neutral, neutral)
    }

    pub(super) fn encode(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<EncodedFrame> {
        if !self.enabled {
            return Ok(self.encoder.encode_frame(y, u, v, false));
        }
        // A worker can jump to another group after its last inter. Advance
        // the logical key clock even if the codec didn't see every picture.
        let input = [y, u, v];
        let interval = self.encoder.config().keyframe_interval;
        let offset = if self.remaining == 0 { 0 } else { (interval - self.remaining) as usize };
        let frame = if let Some(packet) = self.replay(input, offset)? {
            self.hits += 1;
            self.key_hits += u64::from(packet.key);
            packet
        } else {
            self.submitted += 1;
            let frame = self.encoder.encode_frame(y, u, v, offset == 0);
            if frame.is_empty() {
                return Ok(frame);
            }
            if self.screen {
                self.observe_screen(&frame);
            } else {
                self.record(input, &frame);
            }
            frame
        };
        self.remaining = if offset == 0 { interval - 1 } else { self.remaining - 1 };
        Ok(frame)
    }

    /// VP9 §6.2. The pinned profile-0 key refreshes every slot. A shown
    /// error-resilient inter must refresh slot zero. Forget the previous
    /// candidate even if a future encoder emits a different header.
    fn observe_screen(&mut self, frame: &EncodedFrame) {
        self.sample = None;
        let refreshes_last = if frame.key { frame.data.starts_with(&[0x82, 0x49, 0x83, 0x42]) } else { frame.data.starts_with(&[0x87, 0x01]) };
        if self.remaining <= 1 && !frame.key {
            return;
        }
        if refreshes_last
            && frame.q_idx == 0
            && frame.filter_level == 0
            && let Some(last) = self.encoder.reconstruction()
        {
            // frame_marker 10, profile 00, show_existing_frame 1, slot 000.
            // Display leaves both the decoder and encoder references intact.
            let packet = EncodedFrame { data: vec![0x88], key: false, q_idx: 0, filter_level: 0 };
            self.sample = Some(Sample::Stable { packet, source: Arc::new(last) });
        }
    }

    fn replay(&mut self, input: [&[u8]; 3], offset: usize) -> Result<Option<EncodedFrame>> {
        if let Some(prefix) = &self.prefix {
            if prefix.source.each_ref().map(Vec::as_slice) == input {
                if let Some(packet) = prefix.packets.get(offset) {
                    return Ok(Some(packet.clone()));
                }
                // The prefix is discarded at the first source change, so any
                // stable sample here shares the source we just checked.
                return Ok(match &self.sample {
                    Some(Sample::Stable { packet, .. }) => Some(packet.clone()),
                    _ => None,
                });
            }
            // An edit before the physical cursor needs exactly the
            // already emitted prefix. A later edit is at the fixed point.
            if offset > 0 && offset < prefix.packets.len() {
                let [y, u, v] = prefix.source.as_ref();
                for packet in &prefix.packets[..offset] {
                    self.rebuilt += 1;
                    let rebuilt = self.encoder.encode_frame(y, u, v, packet.key);
                    if rebuilt.key != packet.key || rebuilt.data != packet.data {
                        return Err(ExportError::Encode("VP9 reference rebuild disagrees with the emitted GOP prefix".into()));
                    }
                }
                self.sample = None;
                self.previous_len = 0;
            }
            self.prefix = None;
        }
        if offset > 0
            && let Some(Sample::Stable { packet, source }) = &self.sample
            && source.each_ref().map(Vec::as_slice) == input
        {
            return Ok(Some(packet.clone()));
        }
        Ok(None)
    }

    fn record(&mut self, input: [&[u8]; 3], frame: &EncodedFrame) {
        if frame.key {
            self.sample = None;
            self.previous_len = 0;
            let cfg = self.encoder.config();
            let (w, h) = (cfg.width as usize, cfg.height as usize);
            let c = w.div_ceil(2) * h.div_ceil(2);
            self.prefix = (frame.data.len() <= PACKET_LIMIT && input.map(<[u8]>::len) == [w * h, c, c])
                .then(|| Prefix { source: Arc::new(input.map(<[u8]>::to_vec)), packets: vec![frame.clone()] });
            return;
        }
        if let Some(prefix) = &mut self.prefix {
            if prefix.packets.len() < PREFIX_LIMIT && frame.data.len() <= PACKET_LIMIT {
                prefix.packets.push(frame.clone());
            } else {
                self.prefix = None;
            }
        }
        if self.remaining <= 1 {
            self.sample = None;
            return;
        }
        let prev = self.sample.take();
        let len = std::mem::replace(&mut self.previous_len, frame.data.len());
        // Length only decides when to probe. Avoid copying reconstructions on
        // every frame of a moving scene. Always try the first inter after a key.
        if frame.data.len() <= PACKET_LIMIT
            && (len == 0 || len == frame.data.len())
            && let Some(current) = self.encoder.reconstruction()
        {
            let stable = matches!(&prev, Some(Sample::Probe { packet, last }) if packet.data == frame.data && *last == current)
                && current.each_ref().map(Vec::len) == input.map(<[u8]>::len);
            drop(prev);
            self.sample = if stable {
                let source = self.prefix.as_ref().map_or_else(|| Arc::new(input.map(<[u8]>::to_vec)), |prefix| Arc::clone(&prefix.source));
                Some(Sample::Stable { packet: frame.clone(), source })
            } else {
                Some(Sample::Probe { packet: frame.clone(), last: current })
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_video::vp9::decode::Decoder;
    use rayon::prelude::*;

    fn decoded_plane(plane: &craft_video::vp9::decode::Plane, stride: usize, width: usize, height: usize) -> Vec<u8> {
        plane.as_u8().unwrap().chunks(stride).take(height).flat_map(|row| row[..width].iter().copied()).collect()
    }

    #[test]
    fn exact_coverage_keeps_the_colour_controller_and_survives_key_resets() {
        for target_kbps in [None, Some(50)] {
            let cfg = EncoderConfig { width: 17, height: 9, quality: 38, target_kbps, keyframe_interval: 4, ..Default::default() };
            let mut baseline = Vp9Encoder::new(cfg.clone());
            let regular = Tracks::new(cfg.clone(), true, false, false);
            let tracks = Tracks::new(cfg, true, true, false);
            assert_ne!(regular.description(&()), tracks.description(&()));
            let mut pair = super::super::Vp9Pair::new(&tracks, false, false);
            let mut decoder = Decoder::with_threads(1);
            let neutral = [128; 9 * 5];
            for k in 0..11u64 {
                let y = [40 + k as u8 * 9; 17 * 9];
                let rgba: Vec<_> = (0..17 * 9).flat_map(|i| [0u8, 0, 0, ((i * 37 + k * 11) % 256) as u8]).collect();
                let expected = baseline.encode_frame(&y, &neutral, &neutral, false);
                let color = pair.color.encode(&y, &neutral, &neutral).unwrap();
                let alpha = pair.alpha.as_mut().unwrap().encode_coverage(&rgba, &neutral).unwrap();
                tracks.validate(k, &color, Some(&alpha)).unwrap();
                assert_eq!(color.data, expected.data);
                if expected.key {
                    decoder = Decoder::with_threads(1);
                }
                let frames = decoder.decode(&alpha.data, k as i64).unwrap();
                let [frame] = frames.as_slice() else { panic!("expected one coverage picture") };
                assert_eq!(frame.pts, k as i64);
                assert!(decoded_plane(&frame.y, frame.y_stride, 17, 9).into_iter().eq(rgba.as_chunks::<4>().0.iter().map(|p| p[3])));
            }
        }
    }

    fn screen_source(index: usize) -> Picture {
        let mut y = vec![40; 17 * 9];
        let mut u = vec![128; 9 * 5];
        let mut v = vec![128; 9 * 5];
        // A changing last sample on either side of a key, a hold across
        // the second seam, and a later edit on the returning worker.
        if (2..7).contains(&index) {
            u[44] = 181;
        }
        if (5..10).contains(&index) {
            v[44] = 199;
        }
        if (6..16).contains(&index) {
            y[152] = 255;
        }
        [y, u, v]
    }

    #[test]
    fn a_worker_grant_can_change_coverage_packets_under_the_same_screen_request() {
        let cfg = EncoderConfig { width: 17, height: 9, quality: 70, keyframe_interval: 7, ..Default::default() };
        let tracks = Tracks::new(cfg.clone(), true, true, true);
        let alpha = tracks.alpha.as_ref().unwrap();
        let mut granted = Lane::new(alpha, false, true);
        let mut denied = Lane::new(alpha, false, false);
        let [y, u, v] = screen_source(0);
        let next = |lane: &mut Lane| lane.encode(&y, &u, &v).unwrap().data;
        assert_eq!(next(&mut granted), next(&mut denied));
        assert_ne!(next(&mut granted), next(&mut denied));
        assert!(tracks.description(&()).is_none());

        // With lossy coverage too, the request has no effect on either track.
        let regular = Tracks::new(cfg.clone(), true, false, false).description(&()).unwrap();
        assert_eq!(Tracks::new(cfg, true, false, true).description(&()), Some(regular));
    }

    #[test]
    fn screen_holds_decode_exactly_across_parallel_seams_and_seeks() {
        let cfg = EncoderConfig { width: 17, height: 9, quality: 100, keyframe_interval: 7, ..Default::default() };
        let tracks = Tracks::new(cfg.clone(), false, false, true);
        assert_ne!(tracks.description(&()), Tracks::new(cfg.clone(), false, false, false).description(&()));
        let mut workers = [(); 2].map(|_| Lane::new(&cfg, true, true));
        let mut continuous = Decoder::with_threads(1);
        let mut seeking = Decoder::with_threads(1);
        let mut shown = 0;
        for wave in 0..2 {
            let groups: Vec<_> = workers
                .par_iter_mut()
                .enumerate()
                .map(|(worker, lane)| {
                    let start = (wave * 2 + worker) * 7;
                    (start..(start + 7).min(18))
                        .map(|index| {
                            let [y, u, v] = screen_source(index);
                            (index, lane.encode(&y, &u, &v).unwrap())
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            for (index, packet) in groups.into_iter().flatten() {
                tracks.validate(index as u64, &packet, None).unwrap();
                if index % 7 == 0 {
                    seeking = Decoder::with_threads(1);
                } else if screen_source(index) == screen_source(index - 1) {
                    shown += 1;
                }
                let [y, u, v] = screen_source(index);
                for decoder in [&mut continuous, &mut seeking] {
                    let pts = index as i64 * 33;
                    let pictures = decoder.decode(&packet.data, pts).unwrap();
                    let [pic] = pictures.as_slice() else { panic!("expected one timed picture") };
                    assert_eq!(pic.pts, pts);
                    assert_eq!(decoded_plane(&pic.y, pic.y_stride, 17, 9), y);
                    assert_eq!(decoded_plane(&pic.u, pic.uv_stride, 9, 5), u);
                    assert_eq!(decoded_plane(&pic.v, pic.uv_stride, 9, 5), v);
                }
            }
        }
        assert!(shown > 0);
        assert_eq!(continuous.stats().show_existing, shown);
        assert_eq!(workers.iter().map(|lane| lane.hits).sum::<u64>(), shown);
    }

    #[test]
    fn lossy_and_rate_controlled_tracks_never_display_a_reference_instead_of_encoding() {
        for (quality, target_kbps) in [(90, None), (100, Some(50))] {
            let cfg = EncoderConfig { width: 16, height: 16, quality, target_kbps, keyframe_interval: 4, ..Default::default() };
            let mut lane = Lane::new(&cfg, false, true);
            let mut baseline = Vp9Encoder::new(cfg);
            for _ in 0..9 {
                let (y, c) = ([251; 256], [128; 64]);
                assert_eq!(lane.encode(&y, &c, &c).unwrap().data, baseline.encode_frame(&y, &c, &c, false).data);
            }
        }
    }

    #[test]
    fn parallel_holds_match_serial_bytes_reconstruction_and_random_access() {
        // A partial final group, worker reuse, odd chroma edges, and motion
        // on a different plane after each hold. Alpha advances independently.
        let (w, h) = (33usize, 17usize);
        let c = w.div_ceil(2) * h.div_ceil(2);
        let interval = 10;
        for quality in [100, 80] {
            let cfg = EncoderConfig { width: w as u32, height: h as u32, quality, keyframe_interval: interval, ..Default::default() };
            let mut serial = [Vp9Encoder::new(cfg.clone()), Vp9Encoder::new(cfg.clone())];
            let mut workers = [[(); 2]; 2].map(|pair| pair.map(|_| Lane::new(&cfg, true, false)));
            let mut decoders = [(); 2].map(|_| Decoder::with_threads(1));
            for wave in 0..2 {
                let groups: Vec<_> = workers
                    .par_iter_mut()
                    .enumerate()
                    .map(|(i, pair)| {
                        let group = wave * 2 + i;
                        let count = if group == 3 { 6 } else { interval as usize };
                        (0..count)
                            .map(|offset| {
                                let mut color = [vec![64 + group as u8 * 16; w * h], vec![128; c], vec![128; c]];
                                let mut alpha = [vec![255; w * h], vec![128; c], vec![128; c]];
                                if offset >= 7 {
                                    *color[group % 3].last_mut().unwrap() = 32;
                                }
                                if offset >= 5 {
                                    alpha[0][offset] = 0;
                                }
                                pair.iter_mut()
                                    .zip([color, alpha])
                                    .map(|(lane, input)| {
                                        let [y, u, v] = &input;
                                        let packet = lane.encode(y, u, v).unwrap();
                                        (packet, lane.encoder.reconstruction(), input)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                for group in groups {
                    for (offset, pictures) in group.into_iter().enumerate() {
                        for (track, (actual, last, [y, u, v])) in pictures.into_iter().enumerate() {
                            assert_eq!(actual.key, offset == 0);
                            if actual.key {
                                decoders[track] = Decoder::with_threads(1);
                            }
                            assert_eq!(decoders[track].decode(&actual.data, 0).unwrap().len(), 1);
                            let expected = serial[track].encode_frame(&y, &u, &v, false);
                            assert_eq!(actual.data, expected.data);
                            assert_eq!(last, serial[track].reconstruction());
                        }
                    }
                }
            }
            for worker in workers.iter().flatten() {
                assert!(worker.hits > 0);
            }
        }
    }

    #[test]
    fn repeated_keys_and_early_edits_resume_the_serial_reference() {
        // Reuse of a key alone cannot authorize a later reference. Exercise
        // every cut inside the saved prefix, the first live inter and the tail.
        for interval in [1, 2, 3, 4, 9] {
            for cut in 0..interval {
                let cfg = EncoderConfig { width: 17, height: 9, quality: 100, keyframe_interval: interval, ..Default::default() };
                let mut serial = Vp9Encoder::new(cfg.clone());
                let mut lane = Lane::new(&cfg, true, false);
                let mut decoder = Decoder::with_threads(1);
                for group in 0..4 {
                    let before = lane.hits;
                    for offset in 0..interval {
                        let mut y = [32; 17 * 9];
                        let mut u = [128; 9 * 5];
                        let v = [128; 9 * 5];
                        if group == 2 && offset >= cut {
                            u[44] = 220;
                            if offset > cut {
                                y[offset as usize] = 200;
                            }
                        }
                        let emitted = lane.encode(&y, &u, &v).unwrap();
                        let expected = serial.encode_frame(&y, &u, &v, false);
                        assert_eq!(emitted.key, expected.key);
                        assert_eq!(emitted.data, expected.data, "interval {interval}, cut {cut}, group {group}, offset {offset}");
                        if offset == 0 {
                            decoder = Decoder::with_threads(1);
                        }
                        assert_eq!(decoder.decode(&emitted.data, 0).unwrap().len(), 1);
                    }
                    if group == 1 {
                        assert_eq!(lane.hits - before, u64::from(interval), "the second constant group should need no new submissions");
                        assert!(lane.key_hits > 0);
                    }
                    if group == 2 && interval <= 3 {
                        // Before any stable tail, an early cut redoes exactly
                        // the replayed prefix before submitting the edit.
                        assert_eq!(lane.rebuilt, u64::from(cut));
                    }
                }
            }
        }
    }

    #[test]
    fn refuses_to_continue_if_a_rebuilt_key_differs_from_the_emitted_packet() {
        let cfg = EncoderConfig { width: 16, height: 16, keyframe_interval: 4, ..Default::default() };
        let mut lane = Lane::new(&cfg, true, false);
        let c = [128; 64];
        let y = [128; 256];
        for _ in 0..5 {
            lane.encode(&y, &c, &c).unwrap();
        }
        lane.prefix.as_mut().unwrap().packets[0].data[0] ^= 1;
        assert!(matches!(lane.encode(&[16; 256], &c, &c), Err(ExportError::Encode(_))));
    }

    #[test]
    fn varying_rgb_and_last_pixel_coverage_follow_the_reference_alpha_stream() {
        let cfg = EncoderConfig { width: 17, height: 9, quality: 100, keyframe_interval: 6, ..Default::default() };
        let mut serial = Vp9Encoder::new(cfg.clone());
        let mut lane = Lane::new(&cfg, true, false);
        let mut rgba = [255; 17 * 9 * 4];
        for i in 0..14 {
            for p in rgba.as_chunks_mut::<4>().0 {
                p[0] = i * 9;
            }
            if i == 7 {
                *rgba.last_mut().unwrap() = 0;
            }
            let (y, u, v) = craft_video::vp9::alpha_to_yuv420(&rgba, 17, 9);
            let expected = serial.encode_frame(&y, &u, &v, false);
            let actual = lane.encode_coverage(&rgba, &[128; 9 * 5]).unwrap();
            assert_eq!((actual.key, actual.data), (expected.key, expected.data));
        }
        assert!(lane.hits > 0);
    }

    #[test]
    fn rate_debt_survives_holds_and_key_boundaries() {
        let cfg = EncoderConfig { width: 16, height: 16, quality: 80, target_kbps: Some(50), keyframe_interval: 6, ..Default::default() };
        let mut serial = Vp9Encoder::new(cfg.clone());
        let mut lane = Lane::new(&cfg, true, false);
        for i in 0..15 {
            let mut y = [128; 256];
            if i > 9 {
                y[i] = 0;
            }
            let c = [128; 64];
            assert_eq!(lane.encode(&y, &c, &c).unwrap().data, serial.encode_frame(&y, &c, &c, false).data);
        }
        assert_eq!(lane.hits, 0);
    }
}
