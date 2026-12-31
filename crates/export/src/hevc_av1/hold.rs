//! A shown inter frame can be displayed again without advancing LAST or its
//! saved CDFs. A shown key cannot. See AV1 §§5.9, 6.8 and 7. No packet from
//! the previous inter is copied and every output still gets a timed sample.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use craft_video::av1::{Encoder, RateControl, decode::SequenceHeader};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;

use super::{Packet, Pixels, Result, enc_err};
use crate::hardware::next_obu;

pub(super) enum Decision<'a> {
    Encode(Cow<'a, Frame420>),
    Display(Packet),
}

pub(super) struct Hold {
    displays: Arc<AtomicU64>,
    position: u32,
    skipped: bool,
    showable: Option<u64>,
    serial: Option<Weak<Pixels>>,
    parallel: Option<Weak<Frame420>>,
    deep: Option<Deep>,
}

// A 10-bit lane reserves one previous input. It lives either in the
// encoder's scratch or in an immutable producer allocation, never both.
struct Deep {
    size: (u32, u32),
    owner: Option<Owner>,
    _reservation: Arc<dyn MemoryHolder>,
}

enum Owner {
    Serial(Arc<Pixels>),
    Parallel(Arc<Frame420>),
}

impl Owner {
    fn frame(&self) -> Option<&Frame420> {
        match self {
            Self::Serial(pixels) => match pixels.as_ref() {
                Pixels::Yuv420(_, frame) => Some(frame),
                _ => None,
            },
            Self::Parallel(frame) => Some(frame),
        }
    }
}

impl Deep {
    fn save(&mut self, frame: Cow<'_, Frame420>, scratch: &mut Planes<u16>, serial: Option<&Arc<Pixels>>, parallel: Option<&Weak<Frame420>>) -> bool {
        let Frame420::Bits10(p) = frame.as_ref() else { return false };
        if !p.fits(self.size.0, self.size.1) {
            return false;
        }
        // The reservation covers active samples only. Never pin a producer's
        // spare capacity, an RGBA source, or an external surface lease.
        if [&p.y, &p.u, &p.v].iter().all(|v| v.capacity() == v.len()) {
            if let Cow::Owned(Frame420::Bits10(planes)) = frame {
                *scratch = planes;
                return true;
            }
            let owner = parallel.and_then(Weak::upgrade).map(Owner::Parallel).or_else(|| serial.cloned().map(Owner::Serial));
            if let Some(owner) = owner.filter(|o| o.frame().is_some_and(|f| std::ptr::eq(f, frame.as_ref()))) {
                *scratch = Planes::default();
                self.owner = Some(owner);
                return true;
            }
        }
        scratch.y.clone_from(&p.y);
        scratch.u.clone_from(&p.u);
        scratch.v.clone_from(&p.v);
        true
    }
}

impl Hold {
    pub(super) fn new(enc: &Encoder, budget: Option<usize>, displays: Arc<AtomicU64>) -> Option<Self> {
        let cfg = enc.config();
        if !matches!(cfg.rate, RateControl::ConstantQ(_)) || cfg.keyint < 3 {
            return None;
        }
        // Restrict the three-byte display header to the pinned encoder's
        // single-layer syntax. No timing fields, display IDs or film grain.
        let unit = enc.sequence_header_obu();
        let mut rest = unit.as_slice();
        let (1, payload) = next_obu(&mut rest).ok()? else { return None };
        let s = SequenceHeader::parse(payload).ok()?;
        if !rest.is_empty()
            || s.still_picture
            || s.reduced_still_picture_header
            || s.timing_info_present
            || s.frame_id_numbers_present
            || s.enable_order_hint
            || s.film_grain_params_present
        {
            return None;
        }
        // Eight-bit jobs already keep the last widened input in Words.
        let deep = if cfg.bit_depth == 10 {
            let (w, h) = (cfg.width as usize, cfg.height as usize);
            let bytes = (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) * size_of::<u16>();
            Some(Deep { size: (cfg.width, cfg.height), owner: None, _reservation: crate::reuse::Reservation::admit(bytes, budget)? })
        } else {
            None
        };
        Some(Self { displays, position: 0, skipped: false, showable: None, serial: None, parallel: None, deep })
    }

    pub(super) fn bind(&mut self, pixels: &Arc<Pixels>) {
        self.serial = self.showable.map(|_| Arc::downgrade(pixels));
    }

    // Weak identity prevents address recycling even when the deep snapshot
    // uses separate storage. Arc::make_mut must detach before writing.
    // Consume the serial binding even on a switch to an unshared input.
    fn shared(&mut self, pixels: &Pixels) -> bool {
        let serial = self.serial.take().is_some_and(|p| std::ptr::eq(p.as_ptr(), pixels));
        let last = self.parallel.take();
        let Pixels::Held420(frame) = pixels else { return serial };
        self.parallel = Some(Arc::downgrade(frame));
        serial || last.is_some_and(|p| p.as_ptr() == Arc::as_ptr(frame))
    }

    pub(super) fn decide<'a>(&mut self, enc: &mut Encoder, index: u64, pixels: &'a Pixels, previous: &Planes<u16>) -> Result<Decision<'a>> {
        // Count submissions on this lane. Neighbouring groups may have been
        // assigned to other workers. A skipped encode leaves the codec's
        // internal key counter behind until the next closed group.
        if self.position == enc.config().keyint {
            if self.skipped {
                *enc = Encoder::new(enc.config().clone()).map_err(enc_err)?;
            }
            self.position = 0;
            self.skipped = false;
            self.showable = None;
        }
        self.position += 1;
        let shared = self.shared(pixels);
        let adjacent = self.showable.take().and_then(|i| i.checked_add(1)) == Some(index);
        if !adjacent || !shared {
            let cfg = enc.config();
            let frame = pixels.planes(cfg.bit_depth, cfg.width, cfg.height)?;
            let owner = self.deep.as_ref().and_then(|d| d.owner.as_ref());
            let equal = || owner.map_or_else(|| same(&frame, previous), |o| o.frame() == Some(frame.as_ref()));
            if !adjacent || !equal() {
                if let Some(deep) = &mut self.deep {
                    deep.owner = None;
                }
                return Ok(Decision::Encode(frame));
            }
        }
        self.skipped = true;
        self.showable = Some(index);
        self.displays.fetch_add(1, Ordering::Relaxed);
        // OBU_FRAME_HEADER, size 1, show_existing_frame=1, map_idx=0, trailing_one_bit.
        Ok(Decision::Display(Packet { data: vec![0x1a, 1, 0x88], key: false, cto: 0 }))
    }

    pub(super) fn observe(
        &mut self,
        index: u64,
        packet: &craft_video::av1::Packet,
        frame: Cow<'_, Frame420>,
        previous: &mut Planes<u16>,
        owner: Option<&Arc<Pixels>>,
    ) {
        let mut rest = packet.data.as_slice();
        if packet.keyframe {
            return;
        }
        let Ok((6, payload)) = next_obu(&mut rest) else { return };
        // Pinned INTER_FRAME with show_frame, primary_ref_frame=LAST,
        // refresh_frame_flags=1. Refuse any other prefix or extra unit.
        if !rest.is_empty() || !matches!(payload, [0x30, 0, flags, ..] if flags >> 6 == 1) {
            return;
        }
        if let Some(deep) = &mut self.deep
            && !deep.save(frame, previous, owner, self.parallel.as_ref())
        {
            return;
        }
        self.showable = Some(index);
    }
}

pub(super) fn same(frame: &Frame420, previous: &Planes<u16>) -> bool {
    match frame {
        Frame420::Bits10(p) => p == previous,
        Frame420::Bits8(p) => same_words(&p.y, &previous.y) && same_words(&p.u, &previous.u) && same_words(&p.v, &previous.v),
    }
}

// Both AV1 and HEVC can compare an incoming byte plane with the last widened
// input. Reduce fixed blocks without a branch per sample on long equal spans.
// A nonzero difference anywhere rejects the block, including high word bits.
fn same_words(bytes: &[u8], words: &[u16]) -> bool {
    if bytes.len() != words.len() {
        return false;
    }
    let (blocks, tail) = bytes.as_chunks::<64>();
    let (wide, rest) = words.as_chunks::<64>();
    for (a, b) in blocks.iter().zip(wide) {
        let diff = a.iter().zip(b).fold(0u16, |bits, (&x, &y)| bits | (u16::from(x) ^ y));
        if diff != 0 {
            return false;
        }
    }
    tail.iter().zip(rest).all(|(&x, &y)| u16::from(x) == y)
}

#[cfg(test)]
mod tests {
    use craft_video::av1::{EncoderConfig, decode::Decoder};
    use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, RateControlMode};
    use effectcraft_time::FrameRate;

    use super::*;
    use crate::encode::{Codes, VideoEncoder};
    use crate::hevc_av1::Av1;

    #[test]
    fn comparison_checks_every_word_across_blocks_and_tails() {
        let bytes: Vec<u8> = (0..139).collect();
        let mut words: Vec<_> = bytes.iter().copied().map(u16::from).collect();
        assert!(same_words(&bytes, &words));
        assert!(!same_words(&bytes, &words[..138]));
        assert!(!same_words(&bytes[..138], &words));
        for i in 0..words.len() {
            words[i] ^= 256;
            assert!(!same_words(&bytes, &words));
            words[i] ^= 256;
        }
    }

    #[test]
    fn held_inter_decodes_through_chroma_pulses_motion_and_lane_restarts() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            let mut om = OutputModule::for_format(OutputFormat::Av1);
            om.codec.profile = profile;
            om.codec.rate_control = RateControlMode::Quality;
            om.keyframe_interval = 12;
            let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
            let mut encoder = Av1::new(17, 15, FrameRate::new(30, 1), &om, codes).unwrap();
            encoder.hold = Some(Hold::new(&encoder.enc, None, Default::default()).unwrap());
            let mut decoder = Decoder::with_threads(1);
            // The other lane owns the middle group. Seek directly to a later key.
            for start in [0, 24] {
                for offset in 0..12 {
                    let mut p = Planes { y: vec![83u8; 17 * 15], u: vec![125; 9 * 8], v: vec![130; 9 * 8] };
                    match offset {
                        4 => *p.u.last_mut().unwrap() += 1,
                        6 => *p.v.last_mut().unwrap() += 1,
                        8 => *p.y.last_mut().unwrap() += 1,
                        9.. => p.y[..32].fill(203),
                        _ => {}
                    }
                    let frame = if profile == CodecProfile::Main10 {
                        let deep = |v: &[u8]| v.iter().map(|&c| u16::from(c) + 256).collect();
                        Frame420::Bits10(Planes { y: deep(&p.y), u: deep(&p.u), v: deep(&p.v) })
                    } else {
                        Frame420::Bits8(p)
                    };
                    let pixels = Pixels::Held420(Arc::new(frame));
                    let packets = encoder.encode(&pixels, start + offset).unwrap();
                    let [packet] = packets.as_slice() else { panic!("expected one timed sample") };
                    assert_eq!(packet.key, offset == 0);
                    let mut bytes = packet.data.as_slice();
                    let (kind, _) = next_obu(&mut bytes).unwrap();
                    assert_eq!(kind == 3, matches!(offset, 2 | 3 | 10 | 11), "offset={offset}");
                    let pictures = decoder.decode(&packet.data).unwrap();
                    let [picture] = pictures.as_slice() else { panic!("expected one decoded frame") };
                    assert_eq!(picture.planes, encoder.enc.last_reconstruction().unwrap());
                }
            }
        }
    }

    #[test]
    fn mixed_submissions_and_copy_on_write_do_not_revive_an_earlier_picture() {
        let mut om = OutputModule::for_format(OutputFormat::Av1);
        om.codec.profile = CodecProfile::Main;
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 12;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        let mut encoder = Av1::new(16, 16, FrameRate::FPS_25, &om, codes).unwrap();
        encoder.hold = Some(Hold::new(&encoder.enc, None, Default::default()).unwrap());
        let serial = Arc::new(Pixels::Rgba(vec![255; 16 * 16 * 4]));
        let observer = Arc::downgrade(&serial);
        let mut parallel = Pixels::Held420(Arc::new(Frame420::Bits8(Planes { y: vec![16; 256], u: vec![128; 64], v: vec![128; 64] })));
        let displayed = |packets: Vec<Packet>| {
            let [packet] = packets.as_slice() else { panic!("one packet per frame") };
            next_obu(&mut packet.data.as_slice()).unwrap().0 == 3
        };
        let mut submit = |k| displayed(encoder.encode_shared(&serial, k, None).unwrap());
        assert!(!submit(0));
        assert!(!submit(1));
        assert!(submit(2));
        assert!(!displayed(encoder.encode(&parallel, 3).unwrap()));
        assert!(!displayed(encoder.encode_shared(&serial, 4, None).unwrap()));
        drop(serial);
        assert!(observer.upgrade().is_none());
        assert!(!displayed(encoder.encode(&parallel, 5).unwrap()));
        assert!(displayed(encoder.encode(&parallel, 6).unwrap()));
        let Pixels::Held420(frame) = &mut parallel else { panic!("expected held 4:2:0 pixels") };
        let Frame420::Bits8(p) = Arc::make_mut(frame) else { panic!("expected 8-bit planes") };
        p.v[63] += 1;
        assert!(!displayed(encoder.encode(&parallel, 7).unwrap()));
        assert!(displayed(encoder.encode(&parallel, 8).unwrap()));
    }

    #[test]
    fn main10_shared_and_borrowed_witnesses_emit_identical_samples_across_owner_changes() {
        use effectcraft_raster::yuv::Codes420;

        let mut om = OutputModule::for_format(OutputFormat::Av1);
        om.codec.profile = CodecProfile::Main10;
        om.codec.rate_control = RateControlMode::Quality;
        om.keyframe_interval = 8;
        let lane = || {
            let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
            let mut enc = Av1::new(17, 15, FrameRate::FPS_25, &om, codes).unwrap();
            enc.hold = Some(Hold::new(&enc.enc, None, Default::default()).unwrap());
            enc
        };
        let frame = |last| {
            let mut p = Planes { y: vec![312; 17 * 15], u: vec![512; 9 * 8], v: vec![480; 9 * 8] };
            *p.v.last_mut().unwrap() = last;
            Frame420::Bits10(p)
        };
        let plain = |last| Pixels::Yuv420(Codes420::Ten.into(), frame(last));
        let mut reference = lane();
        let mut compare = |i, last, actual: Vec<Packet>| {
            let expected = reference.encode(&plain(last), i).unwrap();
            let ([a], [b]) = (actual.as_slice(), expected.as_slice()) else { panic!("expected one picture") };
            assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "picture {i}");
        };
        let mut enc = lane();
        let serial = Arc::new(plain(480));
        let prior = Arc::downgrade(&serial);
        compare(0, 480, enc.encode_shared(&serial, 0, None).unwrap());
        compare(1, 480, enc.encode_shared(&serial, 1, None).unwrap());
        drop(serial);
        assert!(prior.upgrade().is_some() && enc.planes.buf.y.capacity() == 0);
        compare(2, 480, enc.encode(&plain(480), 2).unwrap());

        let mut parallel = Arc::new(frame(481));
        compare(3, 481, enc.encode(&Pixels::Held420(parallel.clone()), 3).unwrap());
        assert!(prior.upgrade().is_none());
        let before = Arc::downgrade(&parallel);
        let Frame420::Bits10(p) = Arc::make_mut(&mut parallel) else { panic!("expected 10-bit planes") };
        *p.v.last_mut().unwrap() = 482;
        assert!(before.upgrade().is_some());
        compare(4, 482, enc.encode(&Pixels::Held420(parallel), 4).unwrap());
        assert!(before.upgrade().is_none());

        // Spare capacity must not outlive the submission on the lane budget.
        let mut oversized = plain(483);
        let Pixels::Yuv420(_, Frame420::Bits10(p)) = &mut oversized else { panic!("expected 10-bit 4:2:0 pixels") };
        p.v.reserve(1024);
        let oversized = Arc::new(oversized);
        let slack = Arc::downgrade(&oversized);
        compare(5, 483, enc.encode_shared(&oversized, 5, None).unwrap());
        drop(oversized);
        assert!(slack.upgrade().is_none());
        compare(6, 483, enc.encode(&plain(483), 6).unwrap());
        let last = Arc::new(plain(484));
        let tail = Arc::downgrade(&last);
        compare(7, 484, enc.encode_shared(&last, 7, None).unwrap());
        drop(last);
        assert!(tail.upgrade().is_some() && enc.planes.buf.v.capacity() == 0);
        compare(8, 484, enc.encode(&plain(484), 8).unwrap());
        assert!(tail.upgrade().is_none());
    }

    #[test]
    fn bitrate_history_and_denied_deep_storage_decline_holds() {
        let mut cfg = EncoderConfig::new(32, 32, 30, 1);
        cfg.rate = RateControl::Bitrate { kbps: 500 };
        assert!(Hold::new(&Encoder::new(cfg.clone()).unwrap(), None, Default::default()).is_none());
        cfg.rate = RateControl::ConstantQ(80);
        cfg.bit_depth = 10;
        assert!(Hold::new(&Encoder::new(cfg).unwrap(), Some(0), Default::default()).is_none());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod movie;
