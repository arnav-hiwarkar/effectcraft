//! Skip even input preparation on an immutable renderer hold. The identity
//! establishes the input. It never establishes a VP9 reference on its own.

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
    Probe { packets: Packets, last: (Picture, Option<Picture>), permit: Permit },
    Stable { packets: Packets, _permit: Permit },
    Declined,
}

pub(in crate::webm) struct Shared {
    previous: Option<Source>,
    proof: Proof,
    scratch: usize,
    acquire: fn(usize) -> Option<Permit>,
    skipped: bool,
    hits: u64,
}

impl Shared {
    pub(in crate::webm) fn new(tracks: &Tracks) -> Option<Self> {
        let cfg = &tracks.color;
        if cfg.keyframe_interval < 4 || cfg.target_kbps.is_some() || tracks.screen {
            return None;
        }
        let mut scratch = Lane::probe_scratch(cfg)?;
        if let Some(alpha) = &tracks.alpha {
            scratch = scratch.checked_add(Lane::probe_scratch(alpha)?)?;
        }
        Some(Self { previous: None, proof: Proof::Cold, scratch, acquire: |bytes| credits::try_acquire(Stage::Encode, bytes), skipped: false, hits: 0 })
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
        let repeated = self.previous.as_ref().zip(current.as_ref()).is_some_and(|(a, b)| a.same(b));
        self.previous = current;
        if offset == 0 {
            self.proof = Proof::Cold;
        } else if !repeated {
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
            let frame = packets.timed(rate, k);
            if offset + 1 == interval {
                // The mux owns its copy. A parked worker may not receive
                // another key for a long time, so return the credit now.
                self.proof = Proof::Cold;
            }
            return Ok(frame);
        }
        let frame = submit(color, alpha)?;
        if repeated && offset > 0 {
            // Ignore two-frame runs after edits (e.g. doubled footage).
            // Reserve space only with room to confirm AND replay a packet.
            match self.proof {
                Proof::Changed => self.proof = Proof::Cold,
                Proof::Cold if offset + 2 < interval => self.observe(color, alpha.as_ref(), &frame),
                Proof::Probe { .. } if offset + 1 < interval => self.observe(color, alpha.as_ref(), &frame),
                _ => {}
            }
        }
        Ok(frame)
    }

    // One attempt per uninterrupted allocation run per group. A refusal,
    // changed packet or differing LAST stops all further copies for this run.
    fn observe(&mut self, color: &Lane, alpha: Option<&Lane>, frame: &Frame) {
        let prior = std::mem::replace(&mut self.proof, Proof::Declined);
        let eligible = |bytes: &[u8]| bytes.len() <= PACKET_LIMIT && bytes.starts_with(&[0x87, 0x01]);
        if frame.key || !eligible(&frame.data) || !frame.alpha.as_deref().is_none_or(eligible) {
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
                if let Some(permit) = (self.acquire)(self.scratch)
                    && let Some(last) = last()
                {
                    let packets = Packets { color: frame.data.clone(), alpha: frame.alpha.clone() };
                    self.proof = Proof::Probe { packets, last, permit };
                }
            }
            Proof::Probe { packets, last: before, mut permit }
                if packets.color == frame.data && packets.alpha == frame.alpha && last().is_some_and(|after| after == before) =>
            {
                drop(before);
                permit.shrink_to(Stage::Encode, packets.color.capacity() + packets.alpha.as_ref().map_or(0, Vec::capacity));
                self.proof = Proof::Stable { packets, _permit: permit };
            }
            _ => {}
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.hits > 0 {
            log::debug!(target: "effectcraft_export", "VP9 shared input replayed_pairs={}", self.hits);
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
                let Frame420::Bits8(p) = held.as_ref() else {
                    return Err(crate::ExportError::Encode("expected 8-bit planes in test fixture".into()));
                };
                (p, None)
            }
            Pixels::Vp9Alpha(p, a) => (p, Some(a)),
            _ => return Err(crate::ExportError::Encode("unexpected pixel layout in test fixture".into())),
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
                let Frame420::Bits8(p) = Arc::make_mut(&mut source) else { panic!("expected 8-bit planes") };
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
    fn paired_probe_resumes_after_pressure_and_returns_credit_before_the_next_key() {
        const LIMIT: usize = 256 << 10;
        static POOL: credits::Pool = credits::Pool::new(LIMIT);
        let cfg = tracks(true);
        let mut direct = Vp9Pair::new(&cfg, false, false);
        let mut fast = Vp9Pair::new(&cfg, false, true);
        fast.shared.as_mut().unwrap().acquire = |bytes| POOL.acquire(&[(Stage::Encode, bytes)], usize::MAX);
        let owner = Arc::new(Pixels::Vp9Alpha(planes(), vec![255; 153]));
        let busy = POOL.acquire(&[(Stage::Encode, LIMIT)], usize::MAX).unwrap();
        let interval = u64::from(cfg.color.keyframe_interval);
        for k in 0..interval {
            assert!(!compare(&mut fast, &mut direct, &owner, Some(&owner), k));
        }
        drop(busy);
        for k in interval..2 * interval {
            let hit = compare(&mut fast, &mut direct, &owner, Some(&owner), k);
            if k + 2 == 2 * interval {
                assert!(hit && POOL.receipt().live > 0);
            }
            if k + 1 == 2 * interval {
                assert!(hit);
            }
        }
        // The worker still exists and must force a new physical key.
        let next = POOL.acquire(&[(Stage::Encode, LIMIT)], usize::MAX).unwrap();
        assert!(!compare(&mut fast, &mut direct, &owner, Some(&owner), 2 * interval));
        drop(next);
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
