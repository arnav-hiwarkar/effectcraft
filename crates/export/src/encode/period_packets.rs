//! Compressed samples of fresh, closed groups in mux order. The movie loop
//! owns codec eligibility, scheduling and the destination clock.

use std::cmp::Reverse;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use effectcraft_render::memory::MemoryHolder;

use super::Packet;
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
    // Fresh start and last destination. Packet slots stay stable even
    // after their payloads have been released.
    sources: Vec<(usize, u64)>,
    retired: Option<usize>,
    keyint: usize,
    fresh: usize,
    remaining: usize,
    packets: Vec<Packet>,
}

impl PeriodPackets {
    pub(super) fn new(job: &crate::Cx<'_>, comp: &effectcraft_project::Comp, total: u64, keyint: u32, splice: bool) -> Option<Self> {
        let budget = job.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_SEED_BYTES).min(MAX_SEED_BYTES);
        let claim = Claim::new(bytes)?;
        let reservation = Reservation::admit(bytes, budget)?;
        let mut hits = period::plan(job, comp, total, keyint, splice, bytes)?;
        let remaining = bytes.checked_sub(hits.capacity().checked_mul(size_of::<Hit>())?)?;
        let dictionary = Dictionary::new(&hits, keyint as usize, remaining)?;
        job.plan_replay(u64::try_from(hits.len()).ok()?.checked_mul(u64::from(keyint))?);
        hits.reverse();
        let seed = Seed { hits, dictionary, _reservation: reservation, _claim: claim };
        Some(Self { seed: Some(seed) })
    }

    pub(super) fn next_hit(&self) -> Option<u64> {
        Some(self.seed.as_ref()?.hits.last()?.at)
    }

    pub(super) fn capture(&mut self, packets: &[Packet]) {
        if let Some(seed) = &mut self.seed
            && seed.hits.last().and_then(|hit| seed.dictionary.append(packets, hit.captured)).is_none()
        {
            log::debug!(target: "effectcraft_export", "Abandoned HEVC replay after a packet or storage refusal");
            self.seed = None;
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

// The pinned software encoder emits one length-prefixed slice, layer and
// temporal id zero, PPS 0. Check the first-slice flag and the slice type too.
fn closed_sample(packet: &Packet, ordinal: usize) -> bool {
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

impl Dictionary {
    fn new(hits: &[Hit], keyint: usize, room: usize) -> Option<Self> {
        if keyint == 0 || hits.is_empty() || hits.len().checked_mul(size_of::<(usize, u64)>())? > room {
            return None;
        }
        let mut sources = Vec::new();
        sources.try_reserve_exact(hits.len()).ok()?;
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
            sources.push((hit.source, hit.at));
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
        Some(Self { sources, retired: None, keyint, fresh: 0, remaining, packets })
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

    fn group(&mut self, hit: &Hit) -> Option<&[Packet]> {
        self.release()?;
        if self.fresh != hit.captured {
            return None;
        }
        let slot = self.sources.binary_search_by_key(&hit.source, |s| s.0).ok()?;
        let start = slot.checked_mul(self.keyint)?;
        let group = self.packets.get(start..start.checked_add(self.keyint)?)?;
        if group.iter().any(|p| p.data.is_empty()) {
            return None;
        }
        if self.sources[slot].1 == hit.at {
            self.retired = Some(start);
        }
        Some(group)
    }

    fn append(&mut self, packets: &[Packet], expected: usize) -> Option<()> {
        self.release()?;
        if packets.len() > expected.checked_sub(self.fresh)? {
            return None;
        }
        for packet in packets {
            let ordinal = self.fresh % self.keyint;
            if !closed_sample(packet, ordinal) {
                return None;
            }
            let source = self.fresh - ordinal;
            self.fresh += 1;
            if self.sources.binary_search_by_key(&source, |s| s.0).is_err() {
                continue;
            }
            if packet.data.len() > self.remaining {
                return None;
            }
            let mut data = Vec::new();
            data.try_reserve_exact(packet.data.len()).ok()?;
            self.remaining = self.remaining.checked_sub(data.capacity())?;
            data.extend_from_slice(&packet.data);
            self.packets.push(Packet { data, key: packet.key, cto: packet.cto });
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original synthetic length-prefixed slice headers, used only at the
    // dictionary boundary. The encoder test below checks actual packets.
    fn idr(byte: u8, size: usize) -> Packet {
        let mut data = vec![byte; size];
        data[..4].copy_from_slice(&((size - 4) as u32).to_be_bytes());
        data[4..7].copy_from_slice(&[40, 1, 0b10101100]);
        Packet { data, key: true, cto: 0 }
    }

    #[test]
    fn disjoint_loops_share_payload_room_only_after_the_final_borrow() {
        let hits = [Hit { at: 1, source: 0, captured: 1 }, Hit { at: 3, source: 1, captured: 2 }, Hit { at: 4, source: 0, captured: 2 }];
        for again in [false, true] {
            let mut dict = Dictionary::new(&hits[..if again { 3 } else { 2 }], 1, 1024).unwrap();
            dict.append(&[idr(b'A', 640)], 1).unwrap();
            assert_eq!(dict.group(&hits[0]).unwrap()[0].data[7], b'A');
            let second = dict.append(&[idr(b'B', 640)], 2);
            if again {
                // A is still due after the next hit. Refuse instead of evicting it.
                assert!(second.is_none());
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
        let mut dict = Dictionary::new(&hits, 1, 1024).unwrap();
        dict.append(&[idr(b'X', 2048)], 2).unwrap();
        assert!(dict.group(&hits[0]).is_none());
        dict.append(&[idr(b'A', 8)], 2).unwrap();
        assert!(dict.append(&[idr(b'Y', 8)], 2).is_none());
        assert_eq!(dict.group(&hits[0]).unwrap()[0].data[7], b'A');
        dict.append(&[idr(b'Y', 2048), idr(b'B', 8)], 4).unwrap();
        assert_eq!(dict.group(&hits[1]).unwrap()[0].data[7], b'B');
        assert_eq!(dict.group(&hits[2]).unwrap()[0].data[7], b'A');

        let mut bad = Dictionary::new(&hits, 1, 1024).unwrap();
        let mut intro = idr(b'X', 2048);
        intro.key = false;
        assert!(bad.append(&[intro], 2).is_none());
        let mut full = Dictionary::new(&hits, 1, 1024).unwrap();
        assert!(full.append(&[idr(b'X', 8), idr(b'A', 2048)], 2).is_none());
        assert!(full.group(&hits[0]).is_none());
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
        let mut dict = Dictionary::new(&hits, 3, 1 << 20).unwrap();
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
