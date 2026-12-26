//! Hold detection local to one closed-GOP worker and one VP9 stream.
//!
//! At craft-video a754ce6, fixed-quality prediction reads only the visible
//! LAST planes and the previous motion map. The profile-0 inter packets are
//! error resilient, with no previous-frame MV prediction or entropy carry.
//! Thus equal inter packets give equal motion maps. If LAST is also unchanged,
//! encoding the same input again gives the same packet AND the same next state.
//! Recheck these assumptions on codec upgrades. Never apply this to rate debt.

use craft_video::vp9::{EncodedFrame, EncoderConfig, Vp9Encoder};

const PACKET_LIMIT: usize = 64 << 10;

type Picture = [Vec<u8>; 3];

enum Sample {
    Probe { packet: EncodedFrame, last: Picture },
    Stable { packet: EncodedFrame, source: Picture },
}

pub(super) struct Lane {
    encoder: Vp9Encoder,
    enabled: bool,
    remaining: u32,
    previous_len: usize,
    sample: Option<Sample>,
    #[cfg(test)]
    hits: usize,
}

impl Lane {
    /// Two pictures while checking LAST, plus a bounded inter packet.
    pub(super) fn scratch(cfg: &EncoderConfig) -> Option<usize> {
        let (w, h) = (cfg.width as usize, cfg.height as usize);
        let pixels = w.checked_mul(h)?;
        if pixels == 0 || pixels > 4096 * 2160 || cfg.target_kbps.is_some() || cfg.keyframe_interval < 4 {
            return None;
        }
        let picture = pixels + 2 * w.div_ceil(2) * h.div_ceil(2);
        // Reconstruction collects cropped rows into growing vectors.
        Some(4 * picture + PACKET_LIMIT)
    }

    pub(super) fn new(cfg: &EncoderConfig, enabled: bool) -> Self {
        Self {
            encoder: Vp9Encoder::new(cfg.clone()),
            enabled: enabled && Self::scratch(cfg).is_some(),
            remaining: 0,
            previous_len: 0,
            sample: None,
            #[cfg(test)]
            hits: 0,
        }
    }

    pub(super) fn encode(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> EncodedFrame {
        if !self.enabled {
            return self.encoder.encode_frame(y, u, v, false);
        }
        // Count logical pictures. A worker can jump to another group after
        // its last inter, even when the underlying encoder skipped most of it.
        if self.remaining == 0 {
            self.sample = None;
            self.previous_len = 0;
            let frame = self.encoder.encode_frame(y, u, v, true);
            if !frame.is_empty() {
                self.remaining = self.encoder.config().keyframe_interval - 1;
            }
            return frame;
        }
        let input = [y, u, v];
        if let Some(Sample::Stable { packet, source }) = &self.sample
            && source.each_ref().map(Vec::as_slice) == input
        {
            self.remaining -= 1;
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return packet.clone();
        }

        let frame = self.encoder.encode_frame(y, u, v, false);
        if frame.is_empty() {
            return frame;
        }
        self.remaining -= 1;
        let prev = self.sample.take();
        let len = std::mem::replace(&mut self.previous_len, frame.data.len());
        // Length only decides when to probe. Avoid copying reconstructions on
        // every frame of a moving scene. Always try the first inter after a key.
        if self.remaining > 0
            && !frame.key
            && frame.data.len() <= PACKET_LIMIT
            && (len == 0 || len == frame.data.len())
            && let Some(current) = self.encoder.reconstruction()
        {
            let stable = matches!(&prev, Some(Sample::Probe { packet, last }) if packet.data == frame.data && *last == current)
                && current.each_ref().map(Vec::len) == input.map(<[u8]>::len);
            drop(prev);
            self.sample = if stable {
                Some(Sample::Stable { packet: frame.clone(), source: input.map(<[u8]>::to_vec) })
            } else {
                Some(Sample::Probe { packet: frame.clone(), last: current })
            };
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_video::vp9::decode::Decoder;
    use rayon::prelude::*;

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
            let mut workers = [[(); 2]; 2].map(|pair| pair.map(|_| Lane::new(&cfg, true)));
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
                                        let packet = lane.encode(y, u, v);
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
    fn rate_debt_survives_holds_and_key_boundaries() {
        let cfg = EncoderConfig { width: 16, height: 16, quality: 80, target_kbps: Some(50), keyframe_interval: 6, ..Default::default() };
        let mut serial = Vp9Encoder::new(cfg.clone());
        let mut lane = Lane::new(&cfg, true);
        for i in 0..15 {
            let mut y = [128; 256];
            if i > 9 {
                y[i] = 0;
            }
            let c = [128; 64];
            assert_eq!(lane.encode(&y, &c, &c).data, serial.encode_frame(&y, &c, &c, false).data);
        }
        assert_eq!(lane.hits, 0);
    }
}
