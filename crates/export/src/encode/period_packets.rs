//! Compressed samples of fresh, closed groups in mux order. The movie loop
//! owns codec eligibility, scheduling and the destination clock.

use std::cmp::Reverse;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use effectcraft_project::render_queue::{OutputFormat, ReplayMiss};
use effectcraft_render::memory::MemoryHolder;

use super::Packet;
use crate::kept::TrackClock;
use crate::pipeline::period::{self, Hit};
use crate::reuse::Reservation;

// Bound concurrent seeds even when the process memory accountant is uncapped.
const MAX_SEED_BYTES: usize = 32 << 20;
static ROOM: AtomicUsize = AtomicUsize::new(64 << 20);

struct Claim(usize);

impl Claim {
    fn new(bytes: usize) -> Option<Self> {
        ROOM.try_update(Relaxed, Relaxed, |left| left.checked_sub(bytes)).ok()?;
        Some(Self(bytes))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        ROOM.fetch_add(self.0, Relaxed);
    }
}

pub(super) struct PeriodPackets {
    seed: Option<Seed>,
}

struct Seed {
    hits: Vec<Hit>,
    dictionary: Dictionary,
    // Drop the packet storage before releasing either reservation.
    _reservation: Arc<dyn MemoryHolder>,
    _claim: Claim,
}

/// Only a source named by a later hit needs to occupy the packet budget.
/// Count *all* fresh packets, including unretained intros and gaps, to keep
/// offsets in the planner's coordinate system.
struct Dictionary {
    codec: ReplayCodec,
    // Fresh start and last destination. Packet slots stay stable even
    // after their payloads have been released.
    sources: Vec<(usize, u64)>,
    retired: Option<usize>,
    keyint: usize,
    fresh: usize,
    // Pictures planned as hits but now being encoded. They precede the
    // next planned fresh picture and must not shift any source addresses.
    bypass: usize,
    remaining: usize,
    packets: Vec<Packet>,
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Invalid,
    Overflow,
}

impl PeriodPackets {
    pub(super) fn new(job: &crate::Cx<'_>, comp: &effectcraft_project::Comp, total: u64, keyint: u32, splice: bool, codec: ReplayCodec) -> Option<Self> {
        let master = match (job.output.format, &codec) {
            (OutputFormat::ProRes, ReplayCodec::ProRes) if keyint == 1 && period::master_candidate(job, comp, total) => true,
            (OutputFormat::H264, ReplayCodec::Avc(_)) if job.even_groups && keyint >= 2 => false,
            (OutputFormat::Hevc, ReplayCodec::Hevc) | (OutputFormat::Av1, ReplayCodec::Av1(_)) => false,
            _ => return None,
        };
        let budget = job.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_SEED_BYTES).min(MAX_SEED_BYTES);
        let claim = Claim::new(bytes)?;
        let reservation = Reservation::admit(bytes, budget)?;
        let mut hits = if master { period::master_hits(job, comp, total, bytes)? } else { period::plan(job, comp, total, keyint, splice, bytes)? };
        let remaining = bytes.checked_sub(hits.capacity().checked_mul(size_of::<Hit>())?)?;
        let dictionary = Dictionary::new(&hits, keyint as usize, remaining, codec)?;
        job.plan_replay(u64::try_from(hits.len()).ok()?.checked_mul(u64::from(keyint))?);
        hits.reverse();
        let seed = Seed { hits, dictionary, _reservation: reservation, _claim: claim };
        Some(Self { seed: Some(seed) })
    }

    pub(super) fn next_hit(&mut self) -> Option<u64> {
        let seed = self.seed.as_mut()?;
        seed.dictionary.next_hit(&mut seed.hits)
    }

    pub(super) fn has_pending(&self) -> bool {
        self.seed.as_ref().is_some_and(|seed| !seed.hits.is_empty())
    }

    pub(super) fn capture(&mut self, job: &crate::Cx<'_>, packets: &[Packet]) {
        let Some(seed) = &mut self.seed else { return };
        let result = seed.hits.last().ok_or(Refusal::Invalid).and_then(|hit| seed.dictionary.append(packets, hit.captured));
        match result {
            Ok(()) => {}
            Err(Refusal::Overflow) => {
                let _ = job.replay_miss.set(ReplayMiss::Storage);
                log::debug!(target: "effectcraft_export", "Movie samples exceeded replay storage, encoding their repeats fresh");
            }
            Err(Refusal::Invalid) => {
                let _ = job.replay_miss.set(ReplayMiss::Capture);
                log::debug!(target: "effectcraft_export", "Abandoned movie replay after a packet refusal");
                self.seed = None;
            }
        }
    }

    /// Refuse a missing or excess fresh packet before writing any part of a hit.
    pub(super) fn take_group(&mut self, at: u64) -> Option<&[Packet]> {
        let seed = self.seed.as_mut()?;
        let hit = seed.hits.last()?;
        if hit.at != at {
            return None;
        }
        let group = seed.dictionary.group(hit)?;
        seed.hits.pop();
        Some(group)
    }
}

/// The encoder supplies the admission proof, including the exact sequence
/// OBU every AV1 sync sample must carry. Only fresh encoder output enters here.
pub(crate) enum ReplayCodec {
    ProRes,
    Hevc,
    Av1(Vec<u8>),
    Avc(TrackClock),
}

impl ReplayCodec {
    fn accepts(&self, packet: &Packet, ordinal: usize) -> bool {
        match self {
            // The writer already verified the full ProRes header against
            // the output module, including alpha and depth.
            Self::ProRes => ordinal == 0 && super::independent_sample(std::slice::from_ref(packet)) && !packet.data.is_empty(),
            Self::Hevc => closed_sample(packet, ordinal),
            Self::Avc(_) => avc_sample(packet, ordinal),
            Self::Av1(sequence) => closed_av1(packet, ordinal, sequence),
        }
    }
}

fn closed_av1(packet: &Packet, ordinal: usize, sequence: &[u8]) -> bool {
    if packet.key != (ordinal == 0) || packet.cto != 0 {
        return false;
    }
    let mut rest = packet.data.as_slice();
    if packet.key {
        let Some(frame) = rest.strip_prefix(sequence) else { return false };
        rest = frame;
    }
    // Exactly one sized OBU_FRAME without extension. Reject display-only
    // headers, hidden pictures, metadata and extra temporal units.
    if rest.first() != Some(&0x32) {
        return false;
    }
    let Ok((6, payload)) = crate::hardware::next_obu(&mut rest) else { return false };
    if !rest.is_empty() || payload.len() < 6 {
        return false;
    }
    if packet.key {
        // Shown KEY_FRAME, no size override or CDF flags.
        payload[0] == 0x10
    } else {
        // Pinned single-layer INTER_FRAME, shown, primary LAST, refresh
        // slot zero, all seven references in slot zero and no size change.
        payload.starts_with(&[0x30, 0, 0x40, 0, 0])
    }
}

// The pinned software encoder emits one length-prefixed slice, layer and
// temporal id zero, PPS 0. Check the first-slice flag and the slice type too.
pub(super) fn closed_sample(packet: &Packet, ordinal: usize) -> bool {
    let Some((length, nal)) = packet.data.split_first_chunk::<4>() else { return false };
    let [kind, 1, first, second, ..] = nal else { return false };
    if packet.key != (ordinal == 0) || packet.cto != 0 || u32::from_be_bytes(*length) as usize != nal.len() {
        return false;
    }
    if ordinal == 0 {
        // IDR_N_LP, no_output_of_prior_pics_flag = 0, I slice.
        *kind == 20 << 1 && *first >> 2 == 0b101011
    } else {
        // TRAIL_R, P slice, then eight bits of group-relative picture order.
        let poc = ((*first & 7) << 5) | (*second >> 3);
        *kind == 1 << 1 && *first >> 3 == 0b11010 && usize::from(poc) == ordinal
    }
}

/// Validate the actual length-prefixed picture, including multi-slice
/// outputs, before trusting the encoder's sync bit at a new boundary.
fn avc_sample(packet: &Packet, ordinal: usize) -> bool {
    packet.key == (ordinal == 0) && crate::hardware::picture(crate::HardwareCodec::H264, &packet.data) == Ok(packet.key)
}

/// The source has already been drained. Every display tick must occur
/// exactly once within this complete interval before the first mux write.
fn avc_clock(clock: TrackClock, packets: &[Packet]) -> bool {
    let mut seen = [false; 256];
    let Some(slots) = seen.get_mut(..packets.len()) else { return false };
    packets.len() >= 2 && packets.iter().enumerate().all(|(i, p)| {
        clock.shown(i, p.cto).and_then(|at| slots.get_mut(at)).is_some_and(|used| !std::mem::replace(used, true))
    })
}

impl Dictionary {
    fn new(hits: &[Hit], keyint: usize, room: usize, codec: ReplayCodec) -> Option<Self> {
        let room = match &codec {
            ReplayCodec::Hevc | ReplayCodec::ProRes | ReplayCodec::Avc(_) => room,
            ReplayCodec::Av1(sequence) => room.checked_sub(sequence.capacity())?,
        };
        // A long still can replay the same source thousands of times. Only
        // its final destination matters for payload retirement. Count runs
        // before reserving so repeated hits cannot crowd out their own seed.
        let runs = || hits.chunk_by(|a, b| a.source == b.source);
        let count = runs().count();
        if keyint == 0 || count == 0 || count.checked_mul(size_of::<(usize, u64)>())? > room {
            return None;
        }
        let mut sources = Vec::new();
        sources.try_reserve_exact(count).ok()?;
        let room = room.checked_sub(sources.capacity().checked_mul(size_of::<(usize, u64)>())?)?;
        for (i, hit) in hits.iter().enumerate() {
            // A hit at output index N must follow exactly N minus the
            // previously replayed pictures in fresh mux order.
            if !hit.source.is_multiple_of(keyint)
                || !hit.captured.is_multiple_of(keyint)
                || hit.source.checked_add(keyint)? > hit.captured
                || hit.captured.checked_add(i.checked_mul(keyint)?)? != usize::try_from(hit.at).ok()?
            {
                return None;
            }
        }
        for run in runs() {
            let last = run.last()?;
            sources.push((last.source, last.at));
        }
        sources.sort_unstable_by_key(|&(source, at)| (source, Reverse(at)));
        sources.dedup_by_key(|entry| entry.0);
        let frames = sources.len().checked_mul(keyint)?;
        if frames.checked_mul(size_of::<Packet>())? > room {
            return None;
        }
        let mut packets = Vec::new();
        packets.try_reserve_exact(frames).ok()?;
        let remaining = room.checked_sub(packets.capacity().checked_mul(size_of::<Packet>())?)?;
        Some(Self { codec, sources, retired: None, keyint, fresh: 0, bypass: 0, remaining, packets })
    }

    // The caller borrows the group until muxing finishes. Only the next
    // mutable access can return those payload bytes to the dictionary.
    fn release(&mut self) -> Option<()> {
        if let Some(start) = self.retired.take() {
            for packet in self.packets.get_mut(start..start.checked_add(self.keyint)?)? {
                self.remaining = self.remaining.checked_add(packet.data.capacity())?;
                packet.data = Vec::new();
            }
        }
        Some(())
    }

    // Only skip fully observed sources. The next hit with a different
    // captured count has intervening fresh work, so stop at its boundary.
    fn next_hit(&mut self, hits: &mut Vec<Hit>) -> Option<u64> {
        while let Some(hit) = hits.last() {
            if self.fresh != hit.captured {
                return Some(hit.at);
            }
            let slot = self.sources.binary_search_by_key(&hit.source, |s| s.0).ok()?;
            if !self.packets.get(slot.checked_mul(self.keyint)?)?.data.is_empty() {
                return Some(hit.at);
            }
            self.bypass = self.bypass.checked_add(self.keyint)?;
            hits.pop();
        }
        None
    }

    fn group(&mut self, hit: &Hit) -> Option<&[Packet]> {
        self.release()?;
        if self.bypass != 0 || self.fresh != hit.captured {
            return None;
        }
        let slot = self.sources.binary_search_by_key(&hit.source, |s| s.0).ok()?;
        let start = slot.checked_mul(self.keyint)?;
        let group = self.packets.get(start..start.checked_add(self.keyint)?)?;
        if group.iter().any(|p| p.data.is_empty()) || matches!(&self.codec, ReplayCodec::Avc(clock) if !avc_clock(*clock, group)) {
            return None;
        }
        if self.sources[slot].1 == hit.at {
            self.retired = Some(start);
        }
        Some(group)
    }

    fn append(&mut self, packets: &[Packet], expected: usize) -> Result<(), Refusal> {
        self.release().ok_or(Refusal::Invalid)?;
        let left = expected.checked_sub(self.fresh).and_then(|n| n.checked_add(self.bypass)).ok_or(Refusal::Invalid)?;
        if packets.len() > left {
            return Err(Refusal::Invalid);
        }
        let mut result = Ok(());
        for packet in packets {
            if self.bypass != 0 {
                let ordinal = (self.keyint - self.bypass % self.keyint) % self.keyint;
                if !self.codec.accepts(packet, ordinal) {
                    return Err(Refusal::Invalid);
                }
                self.bypass -= 1;
                continue;
            }
            let ordinal = self.fresh % self.keyint;
            if !self.codec.accepts(packet, ordinal) {
                return Err(Refusal::Invalid);
            }
            let source = self.fresh - ordinal;
            self.fresh += 1;
            let Ok(slot) = self.sources.binary_search_by_key(&source, |s| s.0) else { continue };
            let start = slot.checked_mul(self.keyint).ok_or(Refusal::Invalid)?;
            if ordinal == 0 && self.packets.len() != start {
                return Err(Refusal::Invalid);
            }
            // A refused prefix already has a full row of empty slots.
            if ordinal != 0 && self.packets.get(start).is_some_and(|p| p.data.is_empty()) {
                continue;
            }
            if !self.store(packet) {
                // Return the entire prefix, including packets from earlier
                // batches. Keep every later source at its precharged index.
                for p in self.packets.drain(start..) {
                    self.remaining = self.remaining.checked_add(p.data.capacity()).ok_or(Refusal::Invalid)?;
                }
                self.packets.resize_with(start + self.keyint, || Packet { data: Vec::new(), key: false, cto: 0 });
                result = Err(Refusal::Overflow);
            }
        }
        result
    }

    fn store(&mut self, packet: &Packet) -> bool {
        let mut data = Vec::new();
        if packet.data.len() > self.remaining || data.try_reserve_exact(packet.data.len()).is_err() || data.capacity() > self.remaining {
            return false;
        }
        self.remaining -= data.capacity();
        data.extend_from_slice(&packet.data);
        self.packets.push(Packet { data, key: packet.key, cto: packet.cto });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn av1_replay_declines_changed_sequences_delays_and_extra_units() {
        use craft_video::av1::{Encoder, EncoderConfig, Frame};

        let mut encoder = Encoder::new(EncoderConfig::new(16, 16, 30, 1)).unwrap();
        let sequence = encoder.sequence_header_obu();
        let mut next = || {
            let frame = Frame { y: &[96; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
            let p = encoder.encode(&frame).unwrap();
            Packet { data: p.data, key: p.keyframe, cto: 0 }
        };
        let (mut key, mut inter) = (next(), next());
        assert!(closed_av1(&key, 0, &sequence) && closed_av1(&inter, 1, &sequence));
        key.data[sequence.len() - 1] ^= 1;
        assert!(!closed_av1(&key, 0, &sequence));
        inter.cto = 1;
        assert!(!closed_av1(&inter, 1, &sequence));
        inter.cto = 0;
        inter.data.extend_from_within(..);
        assert!(!closed_av1(&inter, 1, &sequence));
    }

    // Original synthetic length-prefixed slice headers, used only at the
    // dictionary boundary. The encoder test below checks actual packets.
    fn idr(byte: u8, size: usize) -> Packet {
        let mut data = vec![byte; size];
        data[..4].copy_from_slice(&((size - 4) as u32).to_be_bytes());
        data[4..7].copy_from_slice(&[40, 1, 0b10101100]);
        Packet { data, key: true, cto: 0 }
    }

    #[test]
    fn avc_replay_requires_an_idr_and_one_display_per_tick() {
        // Synthetic length-prefixed AVC headers. The IDR has a leading SEI
        // and two slices. Decode order is IDR, future anchor, B picture.
        let sample = |key, cto, data| Packet { key, cto, data };
        let idr = sample(true, 1001, vec![0, 0, 0, 2, 6, 0x80, 0, 0, 0, 2, 0x65, 0x80, 0, 0, 0, 2, 0x65, 0x40]);
        let anchor = sample(false, 2002, vec![0, 0, 0, 2, 0x41, 0x80]);
        let b = sample(false, 0, vec![0, 0, 0, 2, 0x01, 0x80]);
        let hit = Hit { at: 3, source: 0, captured: 3 };
        let clock = crate::kept::StreamPlan::even(3, 6, 1001, 1001).even;
        let dictionary = |room| Dictionary::new(std::slice::from_ref(&hit), 3, room, ReplayCodec::Avc(clock.unwrap())).unwrap();
        let mut group = [idr, anchor, b];
        let mut good = dictionary(4096);
        good.append(&group[..1], 3).unwrap();
        assert!(good.group(&hit).is_none());
        good.append(&group[1..], 3).unwrap();
        assert_eq!(good.group(&hit).unwrap().len(), group.len());
        let mut tiny = dictionary(4096 - dictionary(4096).remaining);
        assert_eq!(tiny.append(&group, 3), Err(Refusal::Overflow));
        assert!(tiny.group(&hit).is_none());
        for bad in [1, 1001, 3003, -1001] {
            group[2].cto = bad;
            let mut invalid = dictionary(4096);
            invalid.append(&group, 3).unwrap();
            assert!(invalid.group(&hit).is_none(), "accepted invalid CTO {bad}");
        }
        group[2].cto = 0;
        group[0].data[10] = 0x41;
        assert_eq!(dictionary(4096).append(&group, 3), Err(Refusal::Invalid));
        group[0].data[10] = 0x65;
        group[1].data.pop();
        assert_eq!(dictionary(4096).append(&group, 3), Err(Refusal::Invalid));
    }

    #[test]
    fn long_still_shares_one_retirement_record_but_validates_every_destination() {
        let mut hits = (1..=1024).map(|at| Hit { at, source: 0, captured: 1 }).collect::<Vec<_>>();
        // The caller has paid for the hit list. Only a single seed and a
        // small source index fit in the rest of the reservation.
        let mut dict = Dictionary::new(&hits, 1, 512, ReplayCodec::Hevc).unwrap();
        dict.append(&[idr(b'A', 256)], 1).unwrap();
        for hit in &hits {
            assert_eq!(dict.group(hit).unwrap()[0].data[7], b'A');
        }
        hits[500].at += 1;
        assert!(Dictionary::new(&hits, 1, 512, ReplayCodec::Hevc).is_none());
    }

    #[test]
    fn disjoint_loops_share_payload_room_only_after_the_final_borrow() {
        let hits = [Hit { at: 1, source: 0, captured: 1 }, Hit { at: 3, source: 1, captured: 2 }, Hit { at: 4, source: 0, captured: 2 }];
        for again in [false, true] {
            let mut dict = Dictionary::new(&hits[..if again { 3 } else { 2 }], 1, 1024, ReplayCodec::Hevc).unwrap();
            dict.append(&[idr(b'A', 640)], 1).unwrap();
            assert_eq!(dict.group(&hits[0]).unwrap()[0].data[7], b'A');
            let second = dict.append(&[idr(b'B', 640)], 2);
            if again {
                // A is still due after the next hit. Refuse instead of evicting it.
                assert_eq!(second, Err(Refusal::Overflow));
                assert!(dict.group(&hits[1]).is_none());
                assert_eq!(dict.group(&hits[2]).unwrap()[0].data[7], b'A');
            } else {
                second.unwrap();
                assert_eq!(dict.group(&hits[1]).unwrap()[0].data[7], b'B');
            }
        }
    }

    #[test]
    fn a_large_intro_and_gap_do_not_displace_later_replayed_groups() {
        // Fresh X A, replay A, fresh Y B, replay B A. Only A and B fit.
        let hits = [Hit { at: 2, source: 1, captured: 2 }, Hit { at: 5, source: 3, captured: 4 }, Hit { at: 6, source: 1, captured: 4 }];
        let mut dict = Dictionary::new(&hits, 1, 1024, ReplayCodec::Hevc).unwrap();
        dict.append(&[idr(b'X', 2048)], 2).unwrap();
        assert!(dict.group(&hits[0]).is_none());
        dict.append(&[idr(b'A', 8)], 2).unwrap();
        assert_eq!(dict.append(&[idr(b'Y', 8)], 2), Err(Refusal::Invalid));
        assert_eq!(dict.group(&hits[0]).unwrap()[0].data[7], b'A');
        dict.append(&[idr(b'Y', 2048), idr(b'B', 8)], 4).unwrap();
        assert_eq!(dict.group(&hits[1]).unwrap()[0].data[7], b'B');
        assert_eq!(dict.group(&hits[2]).unwrap()[0].data[7], b'A');

        let mut bad = Dictionary::new(&hits, 1, 1024, ReplayCodec::Hevc).unwrap();
        let mut intro = idr(b'X', 2048);
        intro.key = false;
        assert_eq!(bad.append(&[intro], 2), Err(Refusal::Invalid));
        let mut full = Dictionary::new(&hits, 1, 1024, ReplayCodec::Hevc).unwrap();
        assert_eq!(full.append(&[idr(b'X', 8), idr(b'A', 2048)], 2), Err(Refusal::Overflow));
        assert!(full.group(&hits[0]).is_none());
    }

    #[test]
    fn partial_overflow_keeps_later_sources_aligned_across_fresh_replacements() {
        // A A A B B A B. Overflow only on A's second picture, after
        // retaining its first. The replacement runs must not move B.
        let pair = |byte, size| {
            let mut p = idr(byte, size);
            p.key = false;
            p.data[4..8].copy_from_slice(&[2, 1, 0b11010000, 8]);
            [idr(byte, 400), p]
        };
        let a = pair(b'A', 1200);
        let b = pair(b'B', 400);
        let mut hits = vec![
            Hit { at: 2, source: 0, captured: 2 },
            Hit { at: 4, source: 0, captured: 2 },
            Hit { at: 8, source: 2, captured: 4 },
            Hit { at: 10, source: 0, captured: 4 },
            Hit { at: 12, source: 2, captured: 4 },
        ];
        let mut dict = Dictionary::new(&hits, 2, 1100, ReplayCodec::Hevc).unwrap();
        hits.reverse();
        let room = dict.remaining;
        dict.append(&a[..1], 2).unwrap();
        assert!(dict.remaining < room);
        assert_eq!(dict.append(&a[1..], 2), Err(Refusal::Overflow));
        assert_eq!(dict.remaining, room);
        assert_eq!(dict.next_hit(&mut hits), Some(8));
        dict.append(&a, 4).unwrap();
        dict.append(&a[..1], 4).unwrap();
        dict.append(&[a[1].clone(), b[0].clone(), b[1].clone()], 4).unwrap();
        let first = hits.pop().unwrap();
        assert_eq!(dict.group(&first).unwrap()[0].data, b[0].data);
        assert_eq!(dict.next_hit(&mut hits), Some(12));
        let last = hits.pop().unwrap();
        assert!(dict.group(&last).is_none());
        assert_eq!(dict.append(&a[1..], 4), Err(Refusal::Invalid));
        dict.append(&a, 4).unwrap();
        assert_eq!(dict.group(&last).unwrap()[1].data, b[1].data);
    }

    #[test]
    fn a_spliced_movie_and_seeks_into_each_group_decode_like_a_continuous_encode() {
        use craft_video::hevc::{Encoder, EncoderConfig, Frame, RateControl, decode::Decoder};

        // Original 16x16 planes. Groups A and B differ only in the chroma
        // of their interior picture. X A | A | B | B A | short tail.
        let chroma = [40, 50, 60, 100, 80, 100, 100, 80, 100, 100, 180, 100, 100, 180, 100, 100, 80, 100, 200];
        let make = || {
            let mut cfg = EncoderConfig::new(16, 16, 30_000, 1001);
            cfg.keyint = 3;
            cfg.rate = RateControl::ConstantQp(24);
            Encoder::new(cfg).unwrap()
        };
        let picture = |encoder: &mut Encoder, u| {
            let frame = Frame { y: &[96; 256], u: &[u; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
            let p = encoder.encode(&frame).unwrap();
            Packet { data: p.data, key: p.keyframe, cto: 0 }
        };
        let mut continuous = make();
        let hvcc = continuous.hvcc();
        let mut reference = Vec::new();
        for &u in &chroma {
            picture(&mut continuous, u);
            reference.push(continuous.last_reconstruction().unwrap().clone());
        }
        let fresh = |samples: &[u16]| {
            let mut encoder = make();
            samples.iter().map(|&u| picture(&mut encoder, u)).collect::<Vec<_>>()
        };
        let hits = [Hit { at: 6, source: 3, captured: 6 }, Hit { at: 12, source: 6, captured: 9 }, Hit { at: 15, source: 3, captured: 9 }];
        let mut dict = Dictionary::new(&hits, 3, 1 << 20, ReplayCodec::Hevc).unwrap();
        let mut movie = Vec::new();
        let mut write = |packets: &[Packet]| movie.extend(packets.iter().map(|p| p.data.clone()));
        let intro = fresh(&chroma[..6]);
        dict.append(&intro[..4], 6).unwrap();
        dict.append(&intro[4..], 6).unwrap();
        write(&intro);
        write(dict.group(&hits[0]).unwrap());
        let changed = fresh(&chroma[9..12]);
        dict.append(&changed, 9).unwrap();
        write(&changed);
        write(dict.group(&hits[1]).unwrap());
        write(dict.group(&hits[2]).unwrap());
        write(&fresh(&chroma[18..]));
        assert_eq!(movie.len(), reference.len());

        // Keep A live across B with room for exactly A. The same coded
        // movie must result when B is refused, then made again at its
        // destination. A must survive both the refusal and that fresh run.
        let overhead = (1 << 20) - Dictionary::new(&hits, 3, 1 << 20, ReplayCodec::Hevc).unwrap().remaining;
        let room = intro[3..].iter().map(|p| p.data.len()).sum::<usize>();
        let mut tight = Dictionary::new(&hits, 3, overhead + room, ReplayCodec::Hevc).unwrap();
        let mut queue = Vec::from(hits);
        queue.reverse();
        tight.append(&intro, 6).unwrap();
        assert_eq!(tight.next_hit(&mut queue), Some(6));
        let mut recovered = intro;
        recovered.extend_from_slice(tight.group(&queue.pop().unwrap()).unwrap());
        assert_eq!(tight.next_hit(&mut queue), Some(12));
        assert_eq!(tight.append(&changed, 9), Err(Refusal::Overflow));
        recovered.extend(changed);
        assert_eq!(tight.next_hit(&mut queue), Some(15));
        let replacement = fresh(&chroma[12..15]);
        tight.append(&replacement, 9).unwrap();
        recovered.extend(replacement);
        recovered.extend_from_slice(tight.group(&queue.pop().unwrap()).unwrap());
        recovered.extend(fresh(&chroma[18..]));
        assert!(recovered.iter().map(|p| &p.data).eq(movie.iter()));

        for start in (0..movie.len()).step_by(3) {
            let mut decoder = Decoder::from_hvcc(&hvcc).unwrap();
            let mut decoded = Vec::new();
            for (i, data) in movie.iter().enumerate().skip(start) {
                decoded.extend(decoder.decode(data, i as i64 * 1001).unwrap());
            }
            decoded.extend(decoder.flush());
            assert_eq!(decoded.len(), reference.len() - start);
            for (i, frame) in (start..).zip(decoded) {
                assert_eq!(frame.pts, i as i64 * 1001);
                for (c, plane) in [&frame.y, &frame.u, &frame.v].into_iter().enumerate() {
                    let (width, stride) = if c == 0 { (16, frame.y_stride) } else { (8, frame.uv_stride) };
                    for (at, &value) in reference[i][c].iter().enumerate() {
                        assert_eq!(plane.get(at / width * stride + at % width), value, "seek {start}, frame {i}, plane {c}");
                    }
                }
            }
        }
    }

    #[test]
    fn sync_flags_alone_cannot_authorize_reordered_or_non_idr_groups() {
        use craft_video::hevc::{Encoder, EncoderConfig, Frame, RateControl};

        let mut config = EncoderConfig::new(16, 16, 25, 1);
        config.keyint = 3;
        config.rate = RateControl::ConstantQp(24);
        let mut encoder = Encoder::new(config).unwrap();
        let frame = Frame { y: &[64; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
        let mut picture = || {
            let p = encoder.encode(&frame).unwrap();
            Packet { data: p.data, key: p.keyframe, cto: 0 }
        };
        let mut idr = picture();
        let mut predicted = picture();
        assert!(closed_sample(&idr, 0) && closed_sample(&predicted, 1));
        assert!(!closed_sample(&predicted, 2));
        predicted.key = true;
        assert!(!closed_sample(&predicted, 0));
        idr.data.pop();
        assert!(!closed_sample(&idr, 0));
    }
}
