//! A fixed point of the pinned, single-reference HEVC encoder. An identical
//! source only earns a probe. A P picture must reproduce its entire filtered
//! reference before its slice data can be used on the next identical input.

use std::sync::{Arc, Weak};

use craft_media::bitstream::unescape_rbsp;
use craft_video::hevc::{Encoder, RateControl, decode::params};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;

use super::{ExportError, Packet, Pixels, Region, Result, enc_err, encode_hevc};
use crate::reuse::Reservation;

/// A weak owner prevents address recycling without holding the sample storage.
/// Fresh allocations need a separate comparison against the widened input.
#[derive(Clone)]
pub(super) enum Source {
    Packed(Weak<Frame420>),
    Deep(Weak<Planes<u16>>),
    Serial(Weak<Pixels>),
}

impl Source {
    pub(super) fn new(pixels: &Pixels, serial: Option<&Arc<Pixels>>) -> Option<Self> {
        match pixels {
            Pixels::Held420(p) => Some(Self::Packed(Arc::downgrade(p))),
            Pixels::Hevc10(p) => Some(Self::Deep(Arc::downgrade(p))),
            Pixels::Yuv420(..) => serial.filter(|p| std::ptr::eq(Arc::as_ptr(*p), pixels)).map(|p| Self::Serial(Arc::downgrade(p))),
            _ => None,
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Packed(a), Self::Packed(b)) => a.ptr_eq(b),
            (Self::Deep(a), Self::Deep(b)) => a.ptr_eq(b),
            (Self::Serial(a), Self::Serial(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

struct Stable {
    packet: Packet,
    confirmed: bool,
    _reservation: Arc<dyn MemoryHolder>,
}

pub(super) struct Still {
    // Both counts are local to this lane, excluding complete group replays.
    shown: u32,
    coded: u32,
    previous: Option<Source>,
    // Only a fresh uncached Main submission binds the widening buffer.
    widened: Option<u64>,
    stable: Option<Stable>,
    // By default require an input-exact reference and two matching ordinary
    // P packets. The explicit experiment can also snapshot lossy references.
    automatic: bool,
    budget: Option<usize>,
}

impl Still {
    pub(super) fn for_export(enc: &Encoder, budget: Option<usize>, setting: Option<&std::ffi::OsStr>) -> Option<Self> {
        let automatic = match setting {
            None => true,
            Some(v) if v == "1" => false,
            Some(_) => return None,
        };
        if automatic && (super::render_hints_available() || enc.config().keyint < 4) {
            return None;
        }
        let Some(mut state) = Self::new(enc, budget) else {
            log::debug!(target: "effectcraft_export", "HEVC fixed reference replay declined=configuration");
            return None;
        };
        state.automatic = automatic;
        Some(state)
    }

    pub(super) fn new(enc: &Encoder, budget: Option<usize>) -> Option<Self> {
        let cfg = enc.config();
        if !matches!(cfg.rate, RateControl::ConstantQp(_)) || !(3..=256).contains(&cfg.keyint) {
            return None;
        }
        let [_, sps, pps] = enc.parameter_sets();
        let s = params::Sps::parse(&unescape_rbsp(sps.get(2..)?)).ok()?;
        let p = params::Pps::parse(&unescape_rbsp(pps.get(2..)?)).ok()?;
        let [refs] = s.st_rps.as_slice() else { return None };
        // last_reconstruction() is cropped. Never infer equality of hidden
        // padding. Only the preceding filtered samples can affect prediction.
        if (s.width, s.height) != (cfg.width, cfg.height)
            || s.conf_win != (0, 0, 0, 0)
            || s.log2_max_poc_lsb != 8
            || s.max_num_reorder != 0
            || s.temporal_mvp
            || s.long_term_refs_present
            || s.sao
            || refs.s0.as_slice() != [(-1, true)]
            || !refs.s1.is_empty()
            || p.id != 0
            || p.sps_id != s.id
            || p.num_extra_slice_header_bits != 0
            || p.output_flag_present
            || p.num_ref_idx_l0_default != 1
            || p.tiles_enabled
            || p.entropy_coding_sync
            || p.cu_qp_delta_enabled
        {
            return None;
        }
        Some(Self { shown: 0, coded: 0, previous: None, widened: None, stable: None, automatic: false, budget })
    }

    fn repeated(&self, source: Option<&Source>) -> bool {
        self.shown != 0 && self.previous.as_ref().zip(source).is_some_and(|(a, b)| a.same(b))
    }

    /// Called immediately before preparing this Main input. Either every
    /// sample matches or prepare replaces the scratch with the new picture.
    /// A lane gap, cached group or early identity replay breaks the chain.
    pub(super) fn repacked(&mut self, frame: &Frame420, words: &Planes<u16>, source: Option<&Source>, index: u64, keyint: u32) -> bool {
        let last = self.widened.replace(index);
        self.shown != 0
            && self.shown < keyint
            && last.and_then(|i| i.checked_add(1)) == Some(index)
            && (self.repeated(source) || super::hold::same(frame, words))
    }

    /// With no group cache to populate we can return before widening. Only
    /// the same allocation as the already validated and encoded source fits.
    pub(super) fn replay(&mut self, source: Option<&Source>, keyint: u32) -> Result<Option<Packet>> {
        if !self.repeated(source) {
            return Ok(None);
        }
        self.replay_equal(keyint)
    }

    fn replay_equal(&mut self, keyint: u32) -> Result<Option<Packet>> {
        if self.shown == 0 || self.shown >= keyint {
            return Ok(None);
        }
        let Some(stable) = self.stable.as_mut().filter(|s| s.confirmed) else { return Ok(None) };
        retime(&mut stable.packet, self.shown - 1, self.shown)?;
        log::debug!(target: "effectcraft_export", "HEVC fixed reference replay poc={}", self.shown);
        self.shown += 1;
        Ok(Some(stable.packet.clone()))
    }

    fn begin(&mut self, enc: &mut Encoder, source: Option<Source>) -> Result<()> {
        if self.shown == enc.config().keyint {
            // The physical encoder no longer knows the logical IDR position.
            // A fresh CQ encoder starts with the same parameter sets and IDR.
            if self.shown != self.coded {
                *enc = Encoder::new(enc.config().clone()).map_err(enc_err)?;
            }
            self.shown = 0;
            self.coded = 0;
        }
        self.previous = source;
        self.stable = None;
        Ok(())
    }

    pub(super) fn encode(&mut self, enc: &mut Encoder, p: &Planes<u16>, regions: &[Region], source: Option<Source>, repacked: bool) -> Result<Packet> {
        let keyint = enc.config().keyint;
        let repeat = self.shown < keyint && (repacked || self.repeated(source.as_ref()));
        if repeat && let Some(packet) = self.replay_equal(keyint)? {
            self.previous = source;
            return Ok(packet);
        }
        let candidate = self.stable.take().filter(|s| repeat && !s.confirmed);
        self.begin(enc, source)?;
        let before = if !repeat {
            None
        } else if self.automatic {
            // No speculative full-frame copy on the ordinary export path.
            let input = Reference::Input(p);
            enc.last_reconstruction().filter(|old| input.matches(old)).map(|_| input)
        } else {
            snapshot(enc, p, self.budget)
        };
        let width = enc.config().width as usize;
        let mut packet = encode_hevc(p, enc, width, regions)?;
        if self.coded != self.shown {
            // Motion resumed. The codec still has the exact reference, but
            // its POC trails the display clock until the next IDR.
            retime(&mut packet, self.coded, self.shown)?;
        }
        if let Some(reference) = before
            && enc.last_reconstruction().is_some_and(|after| reference.matches(after))
            && has_poc(&packet, self.shown)
            && packet.data.len() <= 1 << 20
        {
            drop(reference);
            // Both headers passed has_poc. Only their two POC-containing
            // bytes may differ. A mismatch starts another pair of probes.
            let confirmed = !self.automatic || candidate.is_some_and(|old| old.packet.data[8..] == packet.data[8..]);
            if let Some(reservation) = Reservation::admit(packet.data.len(), self.budget) {
                self.stable = Some(Stable { packet: packet.clone(), confirmed, _reservation: reservation });
            }
        }
        self.shown += 1;
        self.coded += 1;
        Ok(packet)
    }
}

/// Repairs advance the same logical clock, but never earn a hold.
pub(super) fn submit(
    state: Option<&mut Still>,
    enc: &mut Encoder,
    p: &Planes<u16>,
    regions: &[Region],
    source: Option<Source>,
    adjacent: bool,
) -> Result<Packet> {
    let Some(state) = state else {
        let width = enc.config().width as usize;
        return encode_hevc(p, enc, width, regions);
    };
    if !adjacent {
        state.previous = None;
    }
    // Parallel lanes and group capture need not preserve an Arc. Exact
    // equality with the current filtered reference is sufficient here:
    // an automatic candidate was itself proven equal to that reference.
    let exact = adjacent
        && state.automatic
        && state.shown != 0
        && state.shown < enc.config().keyint
        && !state.repeated(source.as_ref())
        && enc.last_reconstruction().is_some_and(|old| Reference::Input(p).matches(old));
    state.encode(enc, p, regions, source, exact)
}

// The source outlives this synchronous encode and is never mutated by it.
// Only exact equality to the old filtered reference lets it stand in for
// a snapshot. A lossy but stable reconstruction still needs its own copy.
enum Reference<'a> {
    Input(&'a Planes<u16>),
    Copy([Vec<u16>; 3], Arc<dyn MemoryHolder>),
}

impl Reference<'_> {
    fn matches(&self, reconstruction: &[Vec<u16>; 3]) -> bool {
        match self {
            Self::Input(p) => p.y == reconstruction[0] && p.u == reconstruction[1] && p.v == reconstruction[2],
            Self::Copy(saved, _grant) => saved == reconstruction,
        }
    }
}

fn snapshot<'a>(enc: &Encoder, p: &'a Planes<u16>, budget: Option<usize>) -> Option<Reference<'a>> {
    let reconstruction = enc.last_reconstruction()?;
    let borrowed = Reference::Input(p);
    if borrowed.matches(reconstruction) {
        return Some(borrowed);
    }
    let cfg = enc.config();
    let bytes = (cfg.width as usize).checked_mul(cfg.height as usize)?.checked_mul(3)?;
    if bytes > 32 << 20 {
        return None;
    }
    let grant = Reservation::admit(bytes, budget)?;
    Some(Reference::Copy(reconstruction.clone(), grant))
}

// One length-prefixed TRAIL_R. The first two RBSP bytes contain first_slice=1,
// PPS 0, slice_type P (010), eight POC bits, SPS RPS=1, no active override,
// and five_minus_max_num_merge_cand=0 (1). Neither byte can be zero, so
// replacing these bits cannot add or remove an emulation prevention byte.
fn has_poc(packet: &Packet, poc: u32) -> bool {
    let Some((len, nal)) = packet.data.split_first_chunk::<4>() else { return false };
    let [2, 1, a, b, _, ..] = nal else { return false };
    !packet.key
        && packet.cto == 0
        && u32::from_be_bytes(*len) as usize == nal.len()
        && u32::from(u16::from_be_bytes([*a, *b])) == (0xd005 | (poc << 3))
}

fn retime(packet: &mut Packet, from: u32, to: u32) -> Result<()> {
    if !has_poc(packet, from) || to > 255 {
        return Err(ExportError::Encode("HEVC fixed-reference picture order changed unexpectedly".into()));
    }
    packet.data[6..8].copy_from_slice(&(0xd005 | ((to as u16) << 3)).to_be_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use craft_video::hevc::EncoderConfig;
    use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, RateControlMode};
    use effectcraft_raster::yuv::Yuv420;
    use effectcraft_time::FrameRate;

    use super::*;
    use crate::encode::{Codes, VideoEncoder};
    use crate::hevc_av1::Hevc;

    fn movie(profile: CodecProfile, keyint: u32, total: u64) -> Hevc<'static> {
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.profile = profile;
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = keyint;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        Hevc::new(16, 16, FrameRate::FPS_25, &output, codes, total, None).unwrap()
    }

    fn input(profile: CodecProfile, pulse: u16) -> Arc<Pixels> {
        if profile == CodecProfile::Main10 {
            let mut p = Planes { y: vec![512; 256], u: vec![512; 64], v: vec![512; 64] };
            p.v[63] += pulse;
            Arc::new(Pixels::Held420(Arc::new(Frame420::Bits10(p))))
        } else {
            let mut p = Planes { y: vec![128; 256], u: vec![128; 64], v: vec![128; 64] };
            p.u[63] += pulse as u8;
            Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(p)))
        }
    }

    fn compare(trial: &mut Hevc<'_>, plain: &mut Hevc<'_>, pixels: &Arc<Pixels>, index: u64) {
        let actual = trial.encode_shared(pixels, index, None).unwrap();
        let expected = plain.encode(pixels, index).unwrap();
        let ([a], [b]) = (actual.as_slice(), expected.as_slice()) else { panic!("expected one sample") };
        assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "display index {index}");
        assert_eq!(trial.enc.last_reconstruction(), plain.enc.last_reconstruction());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_job_verifies_two_pictures_before_replay_even_with_a_retained_store() {
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{Comp, ItemKind, Project};
        use effectcraft_render::{NoFootage, disk_cache::DiskCache};

        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let item = Comp::new(16, 16, rate, rate.tick_of(16));
        let comp = project.add_item("Hold", Default::default(), None, ItemKind::Comp(item.into()));
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            let mut output = OutputModule::for_format(OutputFormat::Hevc);
            output.channels = effectcraft_project::render_queue::Channels::Rgb;
            output.codec.rate_control = RateControlMode::Quality;
            output.codec.profile = profile;
            output.keyframe_interval = 12;
            let job = crate::Job {
                project: &project,
                comp,
                settings: &RenderSettings::default(),
                output: &output,
                path: "hold.mp4",
                expr: None,
                footage: &NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage: true, kept: Some(&disk), ..Default::default() },
            };
            let cx = crate::Cx::new(&job);
            let mut plain = Hevc::job_encoder(&cx, (16, 16), rate, codes, 16, Some("0".as_ref())).unwrap();
            let mut trial = Hevc::job_encoder(&cx, (16, 16), rate, codes, 16, None).unwrap();
            assert!(plain.still.is_none());
            if super::super::render_hints_available() {
                assert!(trial.still.is_none());
                continue;
            }
            for i in 0..16 {
                // Fresh allocations include the last chroma sample at the
                // transition. Resume ordinary P encoding, then cross the IDR.
                compare(&mut trial, &mut plain, &input(profile, if i == 8 { 96 } else { 0 }), i);
                let state = trial.still.as_ref().unwrap();
                if i < 3 || i == 12 {
                    assert_eq!(state.coded, state.shown);
                }
                if i == 7 {
                    assert!(state.coded < state.shown);
                }
            }
        }
    }

    #[test]
    fn automatic_probe_cannot_promote_a_different_normalized_payload() {
        let mut trial = movie(CodecProfile::Main, 12, 10);
        let mut plain = movie(CodecProfile::Main, 12, 10);
        let mut state = Still::new(&trial.enc, None).unwrap();
        state.automatic = true;
        trial.still = Some(state);
        let flat = input(CodecProfile::Main, 0);
        compare(&mut trial, &mut plain, &flat, 0);
        compare(&mut trial, &mut plain, &flat, 1);
        let candidate = trial.still.as_mut().unwrap().stable.as_mut().unwrap();
        assert!(!candidate.confirmed);
        *candidate.packet.data.last_mut().unwrap() ^= 1;
        compare(&mut trial, &mut plain, &flat, 2);
        assert!(!trial.still.as_ref().unwrap().stable.as_ref().unwrap().confirmed);
        compare(&mut trial, &mut plain, &flat, 3);
        let state = trial.still.as_ref().unwrap();
        assert_eq!(state.coded, state.shown);
        assert!(state.stable.as_ref().unwrap().confirmed);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn group_hits_skip_widening_but_new_owners_and_partial_tails_take_the_full_path() {
        let mut trial = movie(CodecProfile::Main, 4, 14);
        let mut plain = movie(CodecProfile::Main, 4, 14);
        plain.gop = None;
        let mut pixels = input(CodecProfile::Main, 0);
        let old = Arc::downgrade(&pixels);
        for i in 0..14 {
            if i == 5 {
                // Same words, new allocation. One ordinary comparison can
                // verify it for the rest of this run, even across batches.
                pixels = input(CodecProfile::Main, 0);
                assert!(old.upgrade().is_none());
            } else if i == 7 {
                pixels = input(CodecProfile::Main, 80);
            } else if i == 8 {
                pixels = input(CodecProfile::Main, 0);
            }
            // Release conversion scratch between submissions. A verified
            // hit must be independent of whatever happened to that scratch.
            trial.planes = Default::default();
            let actual = trial.encode_shared(&pixels, i, None).unwrap();
            let expected = plain.encode(&pixels, i).unwrap();
            let ([a], [b]) = (actual.as_slice(), expected.as_slice()) else { panic!("expected one sample") };
            assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "picture {i}");
            if matches!(i, 1..=4 | 6 | 9..=10) {
                assert!(trial.planes.buf.y.is_empty(), "reconverted a held picture at {i}");
            } else {
                assert!(!trial.planes.buf.y.is_empty(), "skipped verification at {i}");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_weak_group_binding_cannot_hide_copy_on_write_at_the_last_chroma_sample() {
        let mut trial = movie(CodecProfile::Main10, 4, 12);
        let mut plain = movie(CodecProfile::Main10, 4, 12);
        plain.gop = None;
        let mut packed = Arc::new(Frame420::Bits10(Planes { y: vec![512; 256], u: vec![512; 64], v: vec![512; 64] }));
        for i in 0..12 {
            if i == 7 {
                let old = Arc::downgrade(&packed);
                let Frame420::Bits10(p) = Arc::make_mut(&mut packed) else { panic!() };
                p.v[63] ^= 1;
                assert!(old.upgrade().is_none());
            }
            let pixels = Pixels::Held420(Arc::clone(&packed));
            let actual = trial.encode(&pixels, i).unwrap();
            let expected = plain.encode(&pixels, i).unwrap();
            let ([a], [b]) = (actual.as_slice(), expected.as_slice()) else { panic!("expected one sample") };
            assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "picture {i}");
            if i == 7 {
                let repaired = &trial.gop.as_ref().unwrap().frames[3];
                let Frame420::Bits10(p) = packed.as_ref() else { panic!() };
                assert!(repaired.matches(p), "cached packet survived a low-bit change");
            }
        }
    }

    #[test]
    fn holds_retime_through_a_gap_chroma_change_and_original_idr() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            let mut trial = movie(profile, 40, 45);
            let mut plain = movie(profile, 40, 45);
            trial.still = Some(Still::new(&trial.enc, None).unwrap());
            let flat = input(profile, 0);
            let pulse = input(profile, 1);
            let changed = input(profile, 96);
            for i in 0..45 {
                let index = if i < 33 { i } else { i + 40 };
                let pixels = match i {
                    35 => &pulse,
                    37..=39 => &changed,
                    _ => &flat,
                };
                let before = trial.still.as_ref().unwrap().coded;
                compare(&mut trial, &mut plain, pixels, index);
                let state = trial.still.as_ref().unwrap();
                match i {
                    32 => assert!(state.coded < state.shown, "must have bypassed real P encodes"),
                    33 | 35 | 37 => assert!(state.coded > before, "gap or changed source reused a slice"),
                    40 => assert!(state.coded < before, "missed the original key boundary"),
                    _ => {}
                }
            }
            assert!(trial.flush().unwrap().is_empty());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_replayed_group_and_late_prefix_repair_advance_only_the_real_lane() {
        let profile = CodecProfile::Main10;
        let mut trial = movie(profile, 8, 28);
        let mut plain = movie(profile, 8, 28);
        plain.gop = None;
        trial.still = Some(Still::new(&trial.enc, None).unwrap());
        let flat = input(profile, 0);
        let changed = input(profile, 80);
        for i in 0..28 {
            compare(&mut trial, &mut plain, if i == 22 { &changed } else { &flat }, i);
            let state = trial.still.as_ref().unwrap();
            if i == 15 {
                assert!(state.coded < state.shown);
            } else if i == 22 {
                assert_eq!(state.coded, state.shown, "catch-up must actually rebuild the prefix");
            }
        }
    }

    #[test]
    fn copy_on_write_breaks_the_binding_even_for_a_single_low_chroma_bit() {
        let mut trial = movie(CodecProfile::Main10, 10, 6);
        let mut plain = movie(CodecProfile::Main10, 10, 6);
        trial.still = Some(Still::new(&trial.enc, None).unwrap());
        let mut planes = Arc::new(Planes { y: vec![512; 256], u: vec![512; 64], v: vec![512; 64] });
        for i in 0..4 {
            compare(&mut trial, &mut plain, &Arc::new(Pixels::Hevc10(Arc::clone(&planes))), i);
        }
        let before = trial.still.as_ref().unwrap().coded;
        assert!(before < 4);
        Arc::make_mut(&mut planes).v[63] ^= 1;
        compare(&mut trial, &mut plain, &Arc::new(Pixels::Hevc10(planes)), 4);
        assert!(trial.still.as_ref().unwrap().coded > before);
    }

    #[test]
    fn padded_or_rate_controlled_pictures_and_denied_memory_cannot_seed_a_replay() {
        let mut cfg = EncoderConfig::new(18, 16, 25, 1);
        cfg.keyint = 10;
        assert!(Still::new(&Encoder::new(cfg.clone()).unwrap(), None).is_none());
        cfg.width = 16;
        cfg.rate = RateControl::Bitrate { kbps: 100 };
        assert!(Still::new(&Encoder::new(cfg).unwrap(), None).is_none());

        let mut trial = movie(CodecProfile::Main, 10, 6);
        trial.still = Some(Still::new(&trial.enc, Some(0)).unwrap());
        let flat = input(CodecProfile::Main, 0);
        for i in 0..6 {
            trial.encode_shared(&flat, i, None).unwrap();
        }
        let state = trial.still.as_ref().unwrap();
        assert_eq!(state.coded, state.shown);
        assert!(state.stable.is_none());
    }

    #[test]
    fn exact_reference_needs_only_packet_space_but_a_one_bit_mismatch_needs_a_snapshot() {
        for profile in [CodecProfile::Main, CodecProfile::Main10] {
            let mut trial = movie(profile, 12, 10);
            let mut plain = movie(profile, 12, 10);
            // Less than the 16x16 reference, enough for a flat P packet.
            let budget = Some(512);
            trial.still = Some(Still::new(&trial.enc, budget).unwrap());
            let flat = input(profile, 0);
            for i in 0..10 {
                compare(&mut trial, &mut plain, &flat, i);
            }
            let state = trial.still.as_ref().unwrap();
            assert!(state.coded < state.shown);
            let [y, u, v] = trial.enc.last_reconstruction().unwrap().clone();
            let mut different = Planes { y, u, v };
            *different.v.last_mut().unwrap() ^= 1;
            assert!(snapshot(&trial.enc, &different, budget).is_none());
            let saved = snapshot(&trial.enc, &different, None).unwrap();
            assert!(saved.matches(trial.enc.last_reconstruction().unwrap()));
        }
    }

    #[test]
    fn repacked_main_holds_match_continuous_encoding_through_pulses_and_lane_gaps() {
        let mut trial = movie(CodecProfile::Main, 40, 47);
        let mut plain = movie(CodecProfile::Main, 40, 47);
        trial.still = Some(Still::new(&trial.enc, None).unwrap());
        for i in 0..47 {
            // No shared owner, even across the long flat run. A new allocation
            // and identical luma must never hide a one-code chroma change.
            let mut p = Planes { y: vec![128u8; 256], u: vec![128; 64], v: vec![128; 64] };
            match i {
                20 => p.y[255] ^= 1,
                25 => p.u[63] ^= 1,
                30 => p.v[63] ^= 1,
                _ => {}
            }
            let index = if i < 16 { i } else { i + 40 };
            let pixels = Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(p));
            let before = trial.still.as_ref().unwrap().coded;
            let actual = trial.encode(&pixels, index).unwrap();
            let expected = plain.encode(&pixels, index).unwrap();
            let ([a], [b]) = (actual.as_slice(), expected.as_slice()) else { panic!("expected one sample") };
            assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto), "display index {index}");
            assert_eq!(trial.enc.last_reconstruction(), plain.enc.last_reconstruction());
            let state = trial.still.as_ref().unwrap();
            match i {
                15 => assert!(state.coded < state.shown, "freshly packed identical samples did not bypass the codec"),
                16 | 20 | 21 | 25 | 26 | 30 | 31 => assert!(state.coded > before, "gap or changed sample reused a slice"),
                40 => assert!(a.key && state.coded < before, "missed the IDR after retiming"),
                _ => {}
            }
        }
    }
}
