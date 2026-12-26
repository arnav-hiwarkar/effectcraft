//! Byte-exact replay for static or sparsely changing AV1 groups. With the pinned encoder
//! a ConstantQ key reads no previous reconstruction, MVs or CDFs. The frame
//! counter only selects keys. A skipped *whole* interval is therefore invisible
//! to the next encode. A skipped prefix must be rebuilt before a changed frame.

mod trail;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_video::av1::{Encoder, Frame, Packet, RateControl};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;

use super::still::Source;
use super::{ExportError, Result, Words, enc_err, hold};
use crate::reuse::Reservation;

const PACKET_ROOM: usize = 1 << 20;

pub(super) enum Decision {
    Fresh,
    Widened,
    Replay(Packet),
}

struct Seed {
    packets: Vec<Packet>,
    remaining: usize,
    // Eight-bit submissions already leave a complete witness in Words.
    deep: Option<Planes<u16>>,
    trail: Option<trail::Trail>,
    room: Arc<dyn MemoryHolder>,
}

pub(super) struct Replay<'a> {
    interval: usize,
    next: usize,
    budget: Option<usize>,
    stop: Option<&'a AtomicBool>,
    seed: Option<Seed>,
    previous: Option<Source>,
    hits: usize,
    rebuilt: usize,
    moving_hits: usize,
}

impl<'a> Replay<'a> {
    pub(super) fn new(enc: &Encoder, total: u64, budget: Option<usize>, stop: Option<&'a AtomicBool>) -> Option<Self> {
        let cfg = enc.config();
        if cfg!(target_arch = "wasm32")
            || !matches!(cfg.rate, RateControl::ConstantQ(_))
            || !(1..=120).contains(&cfg.keyint)
            || total <= u64::from(cfg.keyint)
        {
            return None;
        }
        Some(Self {
            interval: cfg.keyint as usize,
            next: 0,
            budget,
            stop,
            seed: None,
            previous: None,
            hits: 0,
            rebuilt: 0,
            moving_hits: 0,
        })
    }

    // Count only submissions to this encoder. Other workers can own
    // intervening groups, and the final group can end at any ordinal.
    pub(super) fn probe(&mut self, enc: &mut Encoder, frame: &Frame420, words: &mut Words, source: Option<Source>) -> Result<Decision> {
        let last = std::mem::replace(&mut self.previous, source);
        let Some(seed) = &mut self.seed else { return Ok(Decision::Fresh) };
        let shared = last.zip(self.previous.as_ref()).is_some_and(|(a, b)| a.same(b));
        if seed.packets.len() < self.interval {
            let witness = seed.deep.as_mut().unwrap_or(&mut words.buf);
            if shared || hold::same(frame, witness) {
                if let Some(trail) = &mut seed.trail {
                    trail.hold(self.next);
                }
            } else {
                let budget = self.budget.map(|n| n.saturating_sub(seed.room.bytes()));
                if !trail::dense(witness, frame) {
                    if seed.trail.is_none() {
                        seed.trail = trail::Trail::new(witness, self.interval, budget);
                    }
                    if let Some(trail) = &mut seed.trail
                        && trail.record(self.next, witness, frame).is_some()
                    {
                        // Both capture and later seeks change scratch outside
                        // Words::prepare. Its old allocation binding is stale.
                        words.source = None;
                        return Ok(widened(frame));
                    }
                }
                self.seed = None;
                return Ok(Decision::Fresh);
            }
            return Ok(widened(frame));
        }

        let witness = seed.deep.as_mut().unwrap_or(&mut words.buf);
        // An identical owner only proves the preceding input. Moving the
        // expected picture invalidates that shortcut, even across a wrap.
        let moved = seed.trail.as_mut().is_some_and(|trail| {
            if self.next == 0 {
                trail.rewind(witness, self.interval - 1);
                true
            } else {
                trail.advance(witness, self.next)
            }
        });
        if (shared && !moved) || hold::same(frame, witness) {
            let packet = seed.packets[self.next].clone();
            self.next = (self.next + 1) % self.interval;
            self.hits = self.hits.saturating_add(1);
            if seed.trail.is_some() {
                self.moving_hits = self.moving_hits.saturating_add(1);
            }
            return Ok(Decision::Replay(packet));
        }
        if self.next != 0 {
            if let Some(trail) = &mut seed.trail {
                trail.rewind(witness, self.next);
            }
            let w = enc.config().width as usize;
            for (ordinal, expected) in seed.packets[..self.next].iter().enumerate() {
                if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return Err(ExportError::Cancelled);
                }
                if ordinal != 0
                    && let Some(trail) = &mut seed.trail
                {
                    trail.advance(witness, ordinal);
                }
                let input = Frame { y: &witness.y, u: &witness.u, v: &witness.v, y_stride: w, uv_stride: w.div_ceil(2) };
                self.rebuilt = self.rebuilt.saturating_add(1);
                if enc.encode(&input).map_err(enc_err)? != *expected {
                    return Err(enc_err("AV1 group prefix changed during reconstruction"));
                }
            }
        }
        self.seed = None;
        Ok(Decision::Fresh)
    }

    pub(super) fn observe(&mut self, frame: &Frame420, packet: &Packet) {
        let ordinal = self.next;
        self.next = (ordinal + 1) % self.interval;
        if ordinal != 0 && self.seed.is_none() {
            return;
        }
        // A sync flag alone does not establish an independently decodable
        // key. Also require the sequence header and one shown picture.
        if packet.keyframe != (ordinal == 0) || packet.data.len() > PACKET_ROOM || crate::av1_sample_is_key(&packet.data) != Ok(packet.keyframe) {
            self.seed = None;
            return;
        }
        if ordinal == 0 {
            self.seed = Seed::new(frame, self.interval, self.budget);
        }
        if let Some(seed) = &mut self.seed {
            let Some(left) = seed.remaining.checked_sub(packet.data.len()) else {
                self.seed = None;
                return;
            };
            seed.remaining = left;
            seed.packets.push(packet.clone());
        }
    }
}

fn widened(frame: &Frame420) -> Decision {
    match frame {
        Frame420::Bits8(_) => Decision::Widened,
        Frame420::Bits10(_) => Decision::Fresh,
    }
}

impl Drop for Replay<'_> {
    fn drop(&mut self) {
        if self.hits > 0 {
            log::debug!(target: "effectcraft_export", "AV1 group lane replayed={} moving_group_hits={} rebuilt={} encodes_avoided={}",
                self.hits, self.moving_hits, self.rebuilt, self.hits.saturating_sub(self.rebuilt));
        }
    }
}

impl Seed {
    fn new(frame: &Frame420, interval: usize, budget: Option<usize>) -> Option<Self> {
        let deep = match frame {
            Frame420::Bits8(_) => None,
            Frame420::Bits10(p) => Some(p),
        };
        let samples = deep.map_or(0, |p| p.y.len() + p.u.len() + p.v.len());
        let bytes = (PACKET_ROOM + interval * size_of::<Packet>()).checked_add(samples.checked_mul(size_of::<u16>())?)?;
        let room = Reservation::admit(bytes, budget)?;
        Some(Self { packets: Vec::with_capacity(interval), remaining: PACKET_ROOM, deep: deep.cloned(), trail: None, room })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::encode::{Codes, Pixels, VideoEncoder};
    use crate::hevc_av1::Av1;
    use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, RateControlMode};
    use effectcraft_time::FrameRate;

    fn encoder(profile: CodecProfile, keyint: u32, rate: RateControlMode) -> Av1<'static> {
        let mut output = OutputModule::for_format(OutputFormat::Av1);
        output.codec.profile = profile;
        output.codec.rate_control = rate;
        output.keyframe_interval = keyint;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        Av1::new(17, 15, FrameRate::FPS_25, &output, codes).unwrap()
    }

    fn input(profile: CodecProfile, edit: Option<usize>) -> Pixels {
        let mut p = Planes { y: vec![96u8; 17 * 15], u: vec![110; 9 * 8], v: vec![150; 9 * 8] };
        if let Some(i) = edit {
            let plane = match i {
                0 => &mut p.y,
                1 => &mut p.u,
                _ => &mut p.v,
            };
            *plane.last_mut().unwrap() += 80;
        }
        let frame = if profile == CodecProfile::Main10 {
            let deep = |v: &[u8]| v.iter().map(|&x| u16::from(x) * 4 + 1).collect();
            Frame420::Bits10(Planes { y: deep(&p.y), u: deep(&p.u), v: deep(&p.v) })
        } else {
            Frame420::Bits8(p)
        };
        Pixels::Held420(Arc::new(frame))
    }

    #[test]
    fn late_plane_edits_rebuild_before_the_changed_inter_and_next_reference() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            let mut cached = encoder(profile, 4, RateControlMode::Quality);
            let mut fresh = encoder(profile, 4, RateControlMode::Quality);
            cached.replay = Replay::new(&cached.enc, 64, None, None);
            for plane in 0..3 {
                // Another worker takes the intervening groups. Each input
                // here is a new allocation, including every matching one.
                for i in 0..12 {
                    let index = plane as u64 * 24 + (i / 4) * 8 + i % 4;
                    let pixels = input(profile, (i == 10).then_some(plane));
                    let a = cached.encode(&pixels, index).unwrap().pop().unwrap();
                    let b = fresh.encode(&pixels, index).unwrap().pop().unwrap();
                    assert_eq!((a.data, a.key, a.cto), (b.data, b.key, b.cto));
                }
                // A whole group and a two-frame prefix. Even a lossy
                // encoder that hides the edit must miss on its input.
                let replay = cached.replay.as_ref().unwrap();
                assert_eq!(replay.hits, (plane + 1) * 6);
                assert_eq!(replay.rebuilt, (plane + 1) * 2);
            }
        }
    }

    #[test]
    fn overlapping_motion_wraps_and_a_held_input_cannot_hide_a_missing_edit() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            // Tail cells overlap on successive changes, then the U edit
            // holds for one picture. The last picture differs from the key.
            let pictures = [input(profile, None), input(profile, Some(0)), input(profile, Some(1)), input(profile, Some(2))];
            let order = [0, 1, 2, 2, 3, 1];
            for miss in [0, 1, 4] {
                let mut cached = encoder(profile, 6, RateControlMode::Quality);
                let mut fresh = encoder(profile, 6, RateControlMode::Quality);
                cached.replay = Replay::new(&cached.enc, 24, None, None);
                for i in 0..24 {
                    // Repeat the previous allocation precisely when a
                    // different picture is expected, including at wrap.
                    let pos = if i == 18 + miss { i - 1 } else { i };
                    let pixels = &pictures[order[pos % 6]];
                    let a = cached.encode(pixels, i as u64).unwrap().pop().unwrap();
                    let b = fresh.encode(pixels, i as u64).unwrap().pop().unwrap();
                    assert_eq!((a.data, a.key, a.cto), (b.data, b.key, b.cto));
                }
                let replay = cached.replay.as_ref().unwrap();
                assert_eq!(replay.moving_hits, 12 + miss);
                assert_eq!(replay.rebuilt, miss);
            }
        }
    }

    #[test]
    fn only_the_worker_with_a_returning_tail_needs_a_seed() {
        let profile = CodecProfile::Main;
        let mut workers = [encoder(profile, 3, RateControlMode::Quality), encoder(profile, 3, RateControlMode::Quality)];
        for worker in &mut workers {
            worker.replay = Replay::new(&worker.enc, 7, None, None);
        }
        crate::encode::trim_av1_caches(&mut workers, 9..16, 3, |worker| worker.single_gop(3));
        let pixels = input(profile, None);
        for i in 9..16 {
            let lane = ((i - 9) / 3 % 2) as usize;
            workers[lane].encode(&pixels, i).unwrap();
        }
        assert_eq!(workers[0].replay.as_ref().unwrap().hits, 1);
        assert!(workers[1].replay.is_none());
    }

    #[test]
    fn all_intra_replay_requires_quality_and_storage() {
        let profile = CodecProfile::Main;
        let rate = encoder(profile, 1, RateControlMode::Bitrate);
        assert!(Replay::new(&rate.enc, 8, None, None).is_none());
        for budget in [None, Some(0)] {
            let mut cached = encoder(profile, 1, RateControlMode::Quality);
            cached.replay = Replay::new(&cached.enc, 8, budget, None);
            let mut fresh = encoder(profile, 1, RateControlMode::Quality);
            for i in 0..8 {
                let pixels = input(profile, (i == 4).then_some(2));
                let a = cached.encode(&pixels, i).unwrap().pop().unwrap();
                let b = fresh.encode(&pixels, i).unwrap().pop().unwrap();
                assert!(a.key && a.data == b.data);
            }
            assert_eq!(cached.replay.as_ref().unwrap().hits > 0, budget.is_none());
        }
    }

    #[test]
    fn a_shared_picture_must_detach_before_a_chroma_edit() {
        let profile = CodecProfile::Main;
        let mut cached = encoder(profile, 2, RateControlMode::Quality);
        let mut fresh = encoder(profile, 2, RateControlMode::Quality);
        cached.replay = Replay::new(&cached.enc, 8, None, None);
        let mut pixels = input(profile, None);
        for i in 0..4 {
            if i == 3 {
                let Pixels::Held420(frame) = &mut pixels else { unreachable!() };
                let Frame420::Bits8(p) = Arc::make_mut(frame) else { unreachable!() };
                p.v.fill(32);
            }
            let a = cached.encode(&pixels, i).unwrap().pop().unwrap();
            let b = fresh.encode(&pixels, i).unwrap().pop().unwrap();
            assert_eq!(a.data, b.data);
        }
        assert_eq!(cached.replay.as_ref().unwrap().hits, 1);
        let Pixels::Held420(frame) = pixels else { unreachable!() };
        let serial = Arc::new(Pixels::Yuv420(effectcraft_raster::yuv::Codes420::Eight.into(), (*frame).clone()));
        let observer = Arc::downgrade(&serial);
        for i in 4..7 {
            let a = cached.encode_shared(&serial, i, None).unwrap().pop().unwrap();
            let b = fresh.encode(&serial, i).unwrap().pop().unwrap();
            assert_eq!(a.data, b.data);
        }
        drop(serial);
        assert!(observer.upgrade().is_none());
        let changed = input(profile, None);
        assert_eq!(cached.encode(&changed, 7).unwrap()[0].data, fresh.encode(&changed, 7).unwrap()[0].data);
        assert_eq!(cached.replay.as_ref().unwrap().hits, 2);
    }

    #[test]
    fn an_inter_picture_mislabeled_as_a_key_cannot_seed_replay() {
        let profile = CodecProfile::Main;
        let mut fresh = encoder(profile, 2, RateControlMode::Quality);
        let mut replay = Replay::new(&fresh.enc, 4, None, None).unwrap();
        let pixels = input(profile, None);
        fresh.encode(&pixels, 0).unwrap();
        let inter = fresh.encode(&pixels, 1).unwrap().pop().unwrap();
        let Pixels::Held420(frame) = pixels else { unreachable!() };
        replay.observe(&frame, &Packet { data: inter.data, keyframe: true });
        assert!(replay.seed.is_none());
    }

    #[test]
    fn a_stop_request_interrupts_prefix_reconstruction() {
        static STOP: AtomicBool = AtomicBool::new(true);
        let profile = CodecProfile::Main;
        let mut cached = encoder(profile, 2, RateControlMode::Quality);
        cached.replay = Replay::new(&cached.enc, 4, None, Some(&STOP));
        for i in 0..3 {
            cached.encode(&input(profile, None), i).unwrap();
        }
        assert!(matches!(cached.encode(&input(profile, Some(0)), 3), Err(ExportError::Cancelled)));
    }

    #[test]
    fn a_rebuilt_prefix_must_match_the_packet_already_emitted() {
        let profile = CodecProfile::Main;
        let mut cached = encoder(profile, 3, RateControlMode::Quality);
        cached.replay = Replay::new(&cached.enc, 6, None, None);
        for i in 0..3 {
            cached.encode(&input(profile, None), i).unwrap();
        }
        cached.replay.as_mut().unwrap().seed.as_mut().unwrap().packets[0].data.push(0);
        cached.encode(&input(profile, None), 3).unwrap();
        assert!(matches!(cached.encode(&input(profile, Some(1)), 4), Err(ExportError::Encode(_))));
    }
}
