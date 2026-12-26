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
    _deep: Option<Arc<dyn MemoryHolder>>,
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
            Some(crate::reuse::Reservation::admit(bytes, budget)?)
        } else {
            None
        };
        Some(Self { displays, position: 0, skipped: false, showable: None, serial: None, parallel: None, _deep: deep })
    }

    pub(super) fn bind(&mut self, pixels: &Arc<Pixels>) {
        self.serial = self.showable.map(|_| Arc::downgrade(pixels));
    }

    // The weak observer prevents address recycling without keeping the
    // planes alive. Arc::make_mut must detach it before writing. Consume
    // the old serial binding even on a transition to an unshared submission.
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
            if !adjacent || !same(&frame, previous) {
                return Ok(Decision::Encode(frame));
            }
        }
        self.skipped = true;
        self.showable = Some(index);
        self.displays.fetch_add(1, Ordering::Relaxed);
        // OBU_FRAME_HEADER, size 1, show_existing_frame=1, map_idx=0, trailing_one_bit.
        Ok(Decision::Display(Packet { data: vec![0x1a, 1, 0x88], key: false, cto: 0 }))
    }

    pub(super) fn observe(&mut self, index: u64, packet: &craft_video::av1::Packet, frame: &Frame420, previous: &mut Planes<u16>) {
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
        if let Frame420::Bits10(p) = frame {
            previous.y.clone_from(&p.y);
            previous.u.clone_from(&p.u);
            previous.v.clone_from(&p.v);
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
        let Pixels::Held420(frame) = &mut parallel else { unreachable!() };
        let Frame420::Bits8(p) = Arc::make_mut(frame) else { unreachable!() };
        p.v[63] += 1;
        assert!(!displayed(encoder.encode(&parallel, 7).unwrap()));
        assert!(displayed(encoder.encode(&parallel, 8).unwrap()));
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
