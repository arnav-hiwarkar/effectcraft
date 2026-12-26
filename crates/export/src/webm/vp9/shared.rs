//! Skip input preparation on an immutable hold or a byte-equal alpha pair.
//! Neither source proof establishes a VP9 reference on its own.

use std::sync::{Arc, Weak};

use effectcraft_raster::yuv::Frame420;
use effectcraft_time::FrameRate;

use super::{Lane, PACKET_LIMIT, Picture, Tracks};
use crate::Result;
use crate::credits::{self, Permit, Stage};
use crate::encode::Pixels;
use crate::webm::{Frame, frame_ms};

enum Source {
    Planar(Weak<Frame420>),
    Serial(Weak<Pixels>),
}

impl Source {
    fn new(px: &Pixels, serial: Option<&Arc<Pixels>>) -> Option<Self> {
        match px {
            Pixels::Held420(p) => Some(Self::Planar(Arc::downgrade(p))),
            Pixels::Yuv420(..) | Pixels::Rgba(_) | Pixels::Vp9Alpha(..) => {
                serial.filter(|p| std::ptr::eq(Arc::as_ptr(p), px)).map(|p| Self::Serial(Arc::downgrade(p)))
            }
            _ => None,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Planar(a), Self::Planar(b)) => a.ptr_eq(b),
            (Self::Serial(a), Self::Serial(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

/// Parallel alpha draws supply no Arc. Keep one bounded key source per
/// worker, only until an edit. Compare the entire input before every hit,
/// including otherwise invisible RGB and the final odd coverage sample.
struct AlphaKey {
    data: [Vec<u8>; 4],
    _permit: Permit,
}

impl AlphaKey {
    fn planes(px: &Pixels) -> Option<[&[u8]; 4]> {
        match px {
            Pixels::Rgba(rgba) => Some([rgba, &[], &[], &[]]),
            Pixels::Vp9Alpha(p, a) => Some([&p.y, &p.u, &p.v, a]),
            _ => None,
        }
    }

    fn capture(px: &Pixels, acquire: fn(usize) -> Option<Permit>) -> Option<Self> {
        let planes = Self::planes(px)?;
        let bytes = planes.iter().try_fold(0usize, |sum, p| sum.checked_add(p.len()))?;
        if !(1..=4 * 4096 * 2160).contains(&bytes) {
            return None;
        }
        let permit = acquire(bytes)?;
        let mut data = [const { Vec::new() }; 4];
        for (dst, src) in data.iter_mut().zip(planes) {
            dst.try_reserve_exact(src.len()).ok()?;
            dst.extend_from_slice(src);
        }
        Some(Self { data, _permit: permit })
    }

    fn matches(&self, px: &Pixels) -> bool {
        Self::planes(px).is_some_and(|planes| self.data.each_ref().map(Vec::as_slice) == planes)
    }
}

struct Packets {
    color: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

impl Packets {
    fn timed(&self, rate: FrameRate, k: u64) -> Frame {
        Frame {
            ms: frame_ms(rate, k),
            track: 1,
            key: false,
            prev_ms: Some(frame_ms(rate, k - 1)),
            data: self.color.clone(),
            alpha: self.alpha.clone(),
            discard_ns: 0,
        }
    }
}

enum Proof {
    Changed,
    Cold,
    Probe { packets: Packets, last: (Picture, Option<Picture>), permit: Permit, retried: bool },
    Stable { packets: Packets, _permit: Permit },
    Declined,
}

pub(in crate::webm) struct Shared {
    previous: Option<Source>,
    alpha_key: Option<AlphaKey>,
    proof: Proof,
    scratch: usize,
    acquire: fn(usize) -> Option<Permit>,
    skipped: bool,
    requested: u64,
    owned: u64,
    compared: u64,
    alpha_declines: u64,
    repeated: u64,
    probes: u64,
    refused: u64,
    hits: u64,
}

impl Shared {
    pub(in crate::webm) fn new(tracks: &Tracks) -> Option<Self> {
        let cfg = &tracks.color;
        if cfg.keyframe_interval < 4 || cfg.target_kbps.is_some() || tracks.screen {
            return None;
        }
        Lane::scratch(cfg)?;
        Some(Self {
            previous: None,
            alpha_key: None,
            proof: Proof::Cold,
            scratch: tracks.scratch(true),
            acquire: |bytes| credits::try_acquire(Stage::Encode, bytes),
            skipped: false,
            requested: 0,
            owned: 0,
            compared: 0,
            alpha_declines: 0,
            repeated: 0,
            probes: 0,
            refused: 0,
            hits: 0,
        })
    }

    pub(in crate::webm) fn encode(
        &mut self,
        lanes: (&mut Lane, &mut Option<Lane>),
        source: (&Pixels, Option<&Arc<Pixels>>),
        k: u64,
        rate: FrameRate,
        submit: impl FnOnce(&mut Lane, &mut Option<Lane>) -> Result<Frame>,
    ) -> Result<Frame> {
        let (color, alpha) = lanes;
        let interval = u64::from(color.encoder.config().keyframe_interval);
        let offset = k % interval;
        let current = Source::new(source.0, source.1);
        if offset == 0 {
            self.proof = Proof::Cold;
            self.alpha_key = None;
            if alpha.is_some() && source.1.is_none() {
                self.alpha_key = AlphaKey::capture(source.0, self.acquire);
                self.alpha_declines += u64::from(self.alpha_key.is_none());
            }
        }
        let repeated = if offset > 0
            && let Some(key) = &self.alpha_key
        {
            self.compared += 1;
            let same = source.1.is_none() && key.matches(source.0);
            if !same || offset + 1 == interval {
                self.alpha_key = None;
            }
            same
        } else {
            self.previous.as_ref().zip(current.as_ref()).is_some_and(|(a, b)| a.same(b))
        };
        self.requested += 1;
        self.owned += u64::from(current.is_some());
        self.repeated += u64::from(repeated && offset > 0);
        self.previous = current;
        if offset > 0 && !repeated {
            self.proof = Proof::Changed;
        }
        if offset == 0 && self.skipped {
            // The physical since-key counters lag the display clock. A fresh
            // fixed-quality encoder has exactly the scheduled key state.
            for lane in std::iter::once(&mut *color).chain(alpha.iter_mut()) {
                lane.encoder = craft_video::vp9::Vp9Encoder::new(lane.encoder.config().clone());
            }
            self.skipped = false;
        }
        if let Proof::Stable { packets, .. } = &self.proof {
            self.skipped = true;
            self.hits += 1;
            return Ok(packets.timed(rate, k));
        }
        let frame = submit(color, alpha)?;
        if repeated && offset > 0 {
            // Ignore two-frame runs after edits (e.g. doubled footage).
            // Reserve space only with room to confirm AND replay a packet.
            match self.proof {
                Proof::Changed => self.proof = Proof::Cold,
                Proof::Cold if offset + 2 < interval => self.observe(color, alpha.as_ref(), &frame, true),
                Proof::Probe { .. } if offset + 1 < interval => self.observe(color, alpha.as_ref(), &frame, offset + 2 < interval),
                _ => {}
            }
            if matches!(self.proof, Proof::Declined) {
                self.alpha_key = None;
            }
        }
        Ok(frame)
    }

    // A large first residual need not disqualify a whole stationary GOP.
    // Packet size schedules a probe. Only bytes AND LAST can prove a hit.
    fn observe(&mut self, color: &Lane, alpha: Option<&Lane>, frame: &Frame, room: bool) {
        let prior = std::mem::replace(&mut self.proof, Proof::Declined);
        let inter = |bytes: &[u8]| bytes.starts_with(&[0x87, 0x01]);
        if frame.key || !inter(&frame.data) || !frame.alpha.as_deref().is_none_or(inter) {
            return;
        }
        if frame.data.len() > PACKET_LIMIT || frame.alpha.as_ref().is_some_and(|p| p.len() > PACKET_LIMIT) {
            if matches!(prior, Proof::Cold) {
                self.proof = Proof::Cold;
            }
            return;
        }
        let last = || {
            let yuv = color.encoder.reconstruction()?;
            let matte = match alpha {
                Some(lane) => Some(lane.encoder.reconstruction()?),
                None => None,
            };
            Some((yuv, matte))
        };
        match prior {
            Proof::Cold => {
                let Some(permit) = (self.acquire)(self.scratch) else {
                    self.refused += 1;
                    return;
                };
                let Some(last) = last() else { return };
                self.probes += 1;
                let packets = Packets { color: frame.data.clone(), alpha: frame.alpha.clone() };
                self.proof = Proof::Probe { packets, last, permit, retried: false };
            }
            Proof::Probe { packets, last: before, mut permit, retried } => {
                let bytes = |color: &[u8], alpha: &Option<Vec<u8>>| color.len() + alpha.as_ref().map_or(0, Vec::len);
                if room && !retried && bytes(&frame.data, &frame.alpha) < bytes(&packets.color, &packets.alpha) {
                    // Restart once within the existing credit. Discard both
                    // old references before taking the new paired snapshot.
                    drop((before, packets));
                    if let Some(last) = last() {
                        self.probes += 1;
                        let packets = Packets { color: frame.data.clone(), alpha: frame.alpha.clone() };
                        self.proof = Proof::Probe { packets, last, permit, retried: true };
                    }
                } else if packets.color == frame.data && packets.alpha == frame.alpha && last().is_some_and(|after| after == before) {
                    drop(before);
                    permit.shrink_to(Stage::Encode, packets.color.capacity() + packets.alpha.as_ref().map_or(0, Vec::capacity));
                    self.proof = Proof::Stable { packets, _permit: permit };
                }
            }
            _ => {}
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.requested > 0 {
            log::debug!(
                target: "effectcraft_export",
                "VP9 shared input replayed_pairs={} requested={} with_owner={} alpha_compares={} alpha_declines={} repeated_inter={} probes={} credit_refusals={}",
                self.hits,
                self.requested,
                self.owned,
                self.compared,
                self.alpha_declines,
                self.repeated,
                self.probes,
                self.refused
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webm::Vp9Pair;
    use craft_video::vp9::EncoderConfig;
    use effectcraft_raster::yuv::Planes;

    const RATE: FrameRate = FrameRate::FPS_29_97;

    fn tracks(alpha: bool) -> Tracks {
        let cfg = EncoderConfig { width: 17, height: 9, quality: 80, keyframe_interval: 10, ..Default::default() };
        Tracks::new(cfg, alpha, true, false)
    }

    fn planes() -> Planes<u8> {
        Planes { y: vec![128; 17 * 9], u: vec![128; 9 * 5], v: vec![128; 9 * 5] }
    }

    fn submit(color: &mut Lane, alpha: &mut Option<Lane>, px: &Pixels, k: u64) -> Result<Frame> {
        let (p, a) = match px {
            Pixels::Held420(held) => {
                let Frame420::Bits8(p) = held.as_ref() else { unreachable!() };
                (p, None)
            }
            Pixels::Vp9Alpha(p, a) => (p, Some(a)),
            _ => unreachable!(),
        };
        let c = color.encode(&p.y, &p.u, &p.v)?;
        let matte = a.map(|a| alpha.as_mut().unwrap().encode(a, &[128; 45], &[128; 45]).unwrap());
        tracks(alpha.is_some()).validate(k, &c, matte.as_ref())?;
        Ok(Frame {
            ms: frame_ms(RATE, k),
            track: 1,
            key: c.key,
            prev_ms: (k > 0).then(|| frame_ms(RATE, k - 1)),
            data: c.data,
            alpha: matte.map(|frame| frame.data),
            discard_ns: 0,
        })
    }

    fn compare(fast: &mut Vp9Pair, direct: &mut Vp9Pair, px: &Pixels, serial: Option<&Arc<Pixels>>, k: u64) -> bool {
        let expected = submit(&mut direct.color, &mut direct.alpha, px, k).unwrap();
        let mut bypassed = true;
        let shared = fast.shared.as_mut().unwrap();
        let actual = shared
            .encode((&mut fast.color, &mut fast.alpha), (px, serial), k, RATE, |color, alpha| {
                bypassed = false;
                submit(color, alpha, px, k)
            })
            .unwrap();
        assert_eq!((actual.key, actual.ms, actual.prev_ms), (expected.key, expected.ms, expected.prev_ms));
        assert_eq!((actual.data, actual.alpha), (expected.data, expected.alpha), "packet pair at {k}");
        assert_eq!(fast.color.encoder.reconstruction(), direct.color.encoder.reconstruction());
        assert_eq!(fast.alpha.as_ref().map(|a| a.encoder.reconstruction()), direct.alpha.as_ref().map(|a| a.encoder.reconstruction()));
        bypassed
    }

    #[test]
    fn shared_planes_resume_after_copy_on_write_and_force_the_next_key() {
        static POOL: credits::Pool = credits::Pool::new(2 << 20);
        let cfg = tracks(false);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX);
        let mut source = Arc::new(Frame420::Bits8(planes()));
        for k in 0..24 {
            if k == 6 {
                assert_eq!(Arc::strong_count(&source), 1);
                let Frame420::Bits8(p) = Arc::make_mut(&mut source) else { unreachable!() };
                p.v[44] = 244;
            }
            let px = Pixels::Held420(Arc::clone(&source));
            let hit = compare(&mut fast, &mut direct, &px, None, k);
            if k == 5 {
                assert!(hit, "new wrappers must still share the inner allocation");
                assert!(POOL.receipt().live < fast.shared.as_ref().unwrap().scratch);
            }
            if k == 6 || k % 10 == 0 {
                assert!(!hit);
            }
        }
        drop(fast);
        assert_eq!(POOL.receipt().live, 0);
    }

    #[test]
    fn serial_alpha_requires_both_references_and_the_actual_owner() {
        static POOL: credits::Pool = credits::Pool::new(2 << 20);
        let cfg = tracks(true);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX);
        let mut owner = Arc::new(Pixels::Vp9Alpha(planes(), vec![255; 153]));
        let mut edited = vec![255; 153];
        edited[152] = 0;
        let other = Arc::new(Pixels::Vp9Alpha(planes(), edited));
        for k in 0..45 {
            if k == 6 {
                // An unshared edit must invalidate the old proof even when
                // the caller supplies the preceding allocation as a hint.
                assert!(!compare(&mut fast, &mut direct, &other, Some(&owner), k));
                continue;
            }
            if k == 12 {
                // Identical packets cannot justify replay if even one
                // reconstructed coverage sample disagrees.
                let Proof::Probe { last: (_, Some(matte)), .. } = &mut fast.shared.as_mut().unwrap().proof else { panic!("missing probe") };
                matte[0][152] ^= 1;
            }
            if k == 22 {
                // Conversely, matching reconstructions alone do not prove
                // identical motion maps. Require the actual packet too.
                let Proof::Probe { packets, .. } = &mut fast.shared.as_mut().unwrap().proof else { panic!("missing probe") };
                *packets.alpha.as_mut().unwrap().last_mut().unwrap() ^= 1;
            }
            if k == 30 {
                fast.shared.as_mut().unwrap().acquire = |_| None;
            }
            if k == 40 {
                owner = Arc::clone(&other);
            }
            let hit = compare(&mut fast, &mut direct, &owner, Some(&owner), k);
            if k == 5 {
                assert!(hit);
            }
            if k == 7 || k >= 10 {
                assert!(!hit);
            }
        }
        assert_eq!(POOL.receipt().live, 0);
    }

    #[test]
    fn parallel_alpha_checks_the_last_coverage_and_chroma_bytes_and_releases_on_edits() {
        static POOL: credits::Pool = credits::Pool::new(2 << 20);
        let cfg = tracks(true);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX);
        for k in 0..30 {
            if k == 20 {
                fast.shared.as_mut().unwrap().acquire = |_| None;
            }
            let mut p = planes();
            let mut a = vec![255; 153];
            if k == 6 {
                a[152] = 0;
            }
            if k == 16 {
                p.v[44] ^= 1;
            }
            let hit = compare(&mut fast, &mut direct, &Pixels::Vp9Alpha(p, a), None, k);
            if k == 5 || k == 15 {
                assert!(hit);
            }
            if k % 10 >= 6 || k >= 20 {
                assert!(!hit);
                assert_eq!(POOL.receipt().live, 0);
            }
        }
        let mut rgba = vec![255; 4 * 153];
        let key = AlphaKey::capture(&Pixels::Rgba(rgba.clone()), |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX)).unwrap();
        assert!(key.matches(&Pixels::Rgba(rgba.clone())));
        rgba[4 * 153 - 1] = 254;
        assert!(!key.matches(&Pixels::Rgba(rgba)));
    }

    #[test]
    fn oversized_first_inter_waits_without_credit_but_unknown_refresh_declines() {
        let cfg = tracks(false);
        let mut pair = Vp9Pair::new(&cfg, false, true);
        let shared = pair.shared.as_mut().unwrap();
        shared.acquire = |_| panic!("should not snapshot this packet");
        let mut frame = Packets { color: vec![0x87, 0x01], alpha: None }.timed(RATE, 1);
        frame.data.resize(PACKET_LIMIT + 1, 0);
        shared.observe(&pair.color, None, &frame, true);
        assert!(matches!(shared.proof, Proof::Cold));
        frame.data[1] = 0;
        shared.observe(&pair.color, None, &frame, true);
        assert!(matches!(shared.proof, Proof::Declined));
    }

    #[test]
    fn a_smaller_inter_starts_at_most_one_new_proof_and_never_counts_as_a_hit() {
        static POOL: credits::Pool = credits::Pool::new(2 << 20);
        let cfg = tracks(false);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX);
        let px = Pixels::Held420(Arc::new(Frame420::Bits8(planes())));
        for k in 0..21 {
            if matches!(k, 2 | 12 | 13) {
                // Simulate a larger predecessor without touching either
                // encoder or the bytes already delivered to the muxer.
                let Proof::Probe { packets, .. } = &mut fast.shared.as_mut().unwrap().proof else { panic!("missing candidate") };
                packets.color.push(0);
            }
            let hit = compare(&mut fast, &mut direct, &px, None, k);
            assert_eq!(hit, (4..10).contains(&k), "unexpected bypass at {k}");
            if k >= 13 {
                assert_eq!(POOL.receipt().live, 0);
            }
        }
    }

    #[test]
    fn doubled_frames_after_a_cut_and_short_tails_never_request_probe_storage() {
        let cfg = tracks(false);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |_| panic!("no profitable probe");
        let mut px = Pixels::Held420(Arc::new(Frame420::Bits8(planes())));
        for k in 0..10 {
            if matches!(k, 1 | 3 | 5 | 6) {
                px = Pixels::Held420(Arc::new(Frame420::Bits8(planes())));
            }
            assert!(!compare(&mut fast, &mut direct, &px, None, k));
        }
    }
}
