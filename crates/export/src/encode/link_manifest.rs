//! H22 shadow for continuous AVC history replay with audio. Set
//! EFFECTCRAFT_AVC_LINK_SHADOW=1 and enable effectcraft_export info logs
//! (debug for provisional IDR ranges). No cache writes or replay decisions.
//! Kept preflights the full display permutation, sync interval and emission
//! order. Here we check the payload against the mux headers and compare the
//! mix boundaries of replay and write_ready_avc. Neither proves decode
//! equivalence, identical AAC interleaving or successful publication.

use craft_media::isobmff::{CodecConfig, SampleEntry};
use effectcraft_render::disk_cache::{EncodedPacket, Hash128};
use effectcraft_time::FrameRate;

pub(super) fn start(
    entry: &SampleEntry,
    size: (u32, u32),
    rate: FrameRate,
    delay: i64,
    whole: bool,
    audio: bool,
) -> Option<Manifest<impl Fn(&[u8]) -> Option<bool> + use<>>> {
    if !whole || !audio {
        log::info!(target: "effectcraft_export", "AVC link shadow declined whole_replay={whole} audio={audio}");
        return None;
    }
    let headers = match &entry.codec {
        CodecConfig::Avc(config) => crate::hardware::assembly_avc(config, size).map(|picture| (config, picture)),
        _ => None,
    };
    let Some((config, picture)) = headers else {
        log::info!(target: "effectcraft_export", "AVC link shadow declined headers");
        return None;
    };
    let mut header = Hash128::default();
    header.write(&config.to_bytes());
    header.write(&rate.num.to_le_bytes());
    header.write(&rate.den.to_le_bytes());
    header.write(&delay.to_le_bytes());
    Some(Manifest { picture, header, next: 0, groups: 0, segment: Segment { fingerprint: header, ..Default::default() }, changed: 0, invalid: false })
}

#[derive(Default)]
struct Segment {
    start: u64,
    bytes: u64,
    fingerprint: Hash128,
    first_difference: Option<u64>,
}

pub(super) struct Manifest<F> {
    picture: F,
    header: Hash128,
    next: u64,
    groups: u64,
    segment: Segment,
    changed: u64,
    invalid: bool,
}

impl<F: Fn(&[u8]) -> Option<bool>> Manifest<F> {
    // Only compare writers if replay actually reached the boundary implied
    // by the packet history. A scheduling discrepancy invalidates the summary.
    pub(super) fn check_mix(&mut self, index: u64, mixed: u64, expected: u64) {
        if !self.invalid && mixed != expected {
            self.invalid = true;
            log::info!(target: "effectcraft_export", "AVC link shadow declined sample={index} replay_mix={mixed} expected_mix={expected}");
        }
    }

    pub(super) fn observe(&mut self, index: u64, packet: &EncodedPacket, taken: u64, window_end: Option<u64>) {
        if self.invalid {
            return;
        }
        if index != self.next || taken < index || window_end.is_none() || (index == 0 && !packet.key) || (self.picture)(&packet.data) != Some(packet.key) {
            self.invalid = true;
            log::info!(target: "effectcraft_export", "AVC link shadow declined sample={index}");
            return;
        }
        if packet.key && index != 0 {
            self.close_segment();
        }
        let row = &mut self.segment;
        // Diagnostic only. Frame lengths delimit variable-sized packets.
        let len = packet.data.len() as u64;
        row.bytes += len;
        row.fingerprint.write_u64(len);
        row.fingerprint.write(&packet.data);
        row.fingerprint.write(&packet.offset.to_le_bytes());
        row.fingerprint.write(&packet.after.to_le_bytes());
        // Preflight guarantees taken >= index. The ready writer has mixed
        // only through the previous boundary. Replay crosses the next one
        // early if the encoder held this packet, including the final drain.
        if window_end.is_some_and(|end| taken >= end) {
            row.first_difference.get_or_insert(index);
        }
        self.next += 1;
    }

    fn close_segment(&mut self) {
        let row = std::mem::replace(&mut self.segment, Segment { start: self.next, fingerprint: self.header, ..Default::default() });
        self.groups += 1;
        self.changed += u64::from(row.first_difference.is_some());
        log::debug!(target: "effectcraft_export", "AVC link shadow provisional range={}..{} bytes={} fingerprint={:032x} first_mix_difference={:?}",
            row.start, self.next, row.bytes, row.fingerprint.finish(), row.first_difference);
    }

    fn finish(mut self, total: u64) -> Option<(u64, u64)> {
        if self.invalid {
            return None;
        }
        if self.next != total || total == 0 {
            log::info!(target: "effectcraft_export", "AVC link shadow declined incomplete samples={}/{total}", self.next);
            return None;
        }
        self.close_segment();
        Some((self.groups, self.changed))
    }

    pub(super) fn report(self, total: u64) {
        if let Some((groups, changed)) = self.finish(total) {
            log::info!(target: "effectcraft_export", "AVC link shadow samples={total} segments={groups} differing_mix_segments={changed}");
        }
    }
}

#[cfg(test)]
mod tests {
    use craft_video::h264;

    use super::*;

    // Generate an IDR and predicted picture locally with the software encoder.
    fn pictures() -> (SampleEntry, EncodedPacket, EncodedPacket) {
        let mut cfg = h264::EncoderConfig::new(64, 64, 30000, 1001);
        cfg.format = h264::PacketFormat::LengthPrefixed;
        cfg.bframes = 0;
        cfg.slices = 1;
        cfg.scenecut = false;
        let mut enc = h264::Encoder::new(cfg).unwrap();
        let frame = h264::YuvFrame { y: &[64; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
        let mut packets = enc.try_encode(&frame, 0).unwrap();
        packets.extend(enc.try_encode(&frame, 1001).unwrap());
        packets.extend(enc.flush());
        let entry = SampleEntry::avc(craft_media::isobmff::AvcConfig::parse(&enc.avcc()).unwrap(), 64, 64);
        let mut packets = packets.into_iter();
        let mut next = |after| {
            let p = packets.next().unwrap();
            EncodedPacket { data: p.data, key: p.keyframe, offset: (p.pts - p.dts) as i32, after }
        };
        (entry, next(1), next(2))
    }

    #[test]
    fn delayed_burst_and_flushed_singleton_change_mix_boundaries_without_changing_video() {
        let (entry, idr, mut predicted) = pictures();
        let run = |predicted: &EncodedPacket, last: &EncodedPacket| {
            let mut probe = start(&entry, (64, 64), FrameRate::FPS_29_97, 0, true, true).unwrap();
            probe.observe(0, &idr, 0, Some(2));
            probe.observe(1, predicted, u64::from(predicted.after - 1), Some(2));
            let fingerprint = probe.segment.fingerprint.finish();
            probe.observe(2, last, if last.after == u32::MAX { 3 } else { 2 }, Some(3));
            (fingerprint, probe.finish(3).unwrap())
        };
        let mut last = EncodedPacket { after: 3, ..idr.clone() };
        let (original, counts) = run(&predicted, &last);
        assert_eq!(counts, (2, 0));
        predicted.after = 3;
        let (delayed, counts) = run(&predicted, &last);
        assert_ne!(original, delayed);
        assert_eq!(counts, (2, 1));
        last.after = u32::MAX;
        assert_eq!(run(&predicted, &last).1, (2, 2));
    }

    #[test]
    fn replay_must_reach_the_predicted_mix_before_the_packet() {
        let (entry, idr, predicted) = pictures();
        let run = |mixed| {
            let mut probe = start(&entry, (64, 64), FrameRate::FPS_29_97, 0, true, true).unwrap();
            probe.observe(0, &idr, 0, Some(1));
            probe.check_mix(1, mixed, 1);
            probe.observe(1, &predicted, 1, Some(2));
            probe.finish(2)
        };
        assert_eq!(run(1), Some((1, 0)));
        assert!(run(0).is_none());
        assert!(run(2).is_none());
    }

    #[test]
    fn no_summary_for_partial_history_or_a_forged_sync_flag() {
        let (entry, idr, mut predicted) = pictures();
        let probe = || start(&entry, (64, 64), FrameRate::FPS_29_97, 0, true, true).unwrap();
        let mut short = probe();
        short.observe(0, &idr, 0, Some(2));
        assert!(short.finish(2).is_none());
        let mut forged = probe();
        forged.observe(0, &idr, 0, Some(2));
        predicted.key = true;
        forged.observe(1, &predicted, 1, Some(2));
        assert!(forged.finish(2).is_none());
    }
}
