//! Recurrent inputs inside a single closed group. Sharing a retained input
//! does not imply matching references, packet bytes or display positions.

use super::{CachedFrame, Frame420, GopCache, Planes, hold, still};

/// A rejection filter only. Sample the edges and interior of each plane
/// without a full hash or a second pass over all unchanged samples.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Probe([[u16; 5]; 3]);

// For even heights the midpoint is on the left border. Also visit two
// interior samples away from the usual uniform margins of HD/UHD frames.
fn offsets(len: usize) -> [usize; 5] {
    let last = len.saturating_sub(1);
    let inner = last / 11 * 4;
    [0, inner, last - inner, len / 2, last]
}

impl Probe {
    pub(super) fn read(p: &Planes<u16>) -> Self {
        Self([&p.y, &p.u, &p.v].map(|plane| {
            offsets(plane.len()).map(|i| plane.get(i).copied().unwrap_or_default())
        }))
    }
}

/// With no stored probe, stop at the first difference. Look at both
/// chroma planes before scanning an entire unchanged luma plane.
pub(super) fn possible<T: Copy + Into<u16>>(a: [&[T]; 3], b: [&[u16]; 3]) -> bool {
    a.into_iter().zip(b).all(|(x, y)| {
        x.len() == y.len() && (x.is_empty() || offsets(x.len()).into_iter().all(|i| x[i].into() == y[i]))
    })
}

pub(super) fn same_main(frame: &Frame420, words: &Planes<u16>) -> bool {
    let Frame420::Bits8(p) = frame else { return false };
    possible([&p.y, &p.u, &p.v], [&words.y, &words.u, &words.v]) && hold::same(frame, words)
}

pub(super) fn same_deep(a: &Planes<u16>, b: &Planes<u16>) -> bool {
    possible([&a.y, &a.u, &a.v], [&b.y, &b.u, &b.v]) && a == b
}

impl GopCache {
    pub(super) fn bound_frame(&self, source: &still::Source) -> Option<&CachedFrame> {
        self.frames.iter().rev().find(|f| f.bound_to(source))
    }

    /// The immediately preceding picture has already missed. Dense footage
    /// normally fails the probe. Even if all samples collide on a uniform
    /// background, spend at most two more exact comparisons per input.
    pub(super) fn recurrent(&self, p: &Planes<u16>, probe: Probe) -> Option<&CachedFrame> {
        let (last, older) = self.frames.split_last()?;
        let mut candidates =
            older.iter().rev().filter(|f| f.probe == probe && !f.same_picture(last) && f.changes.as_ref().is_none_or(|changes| changes.possible(p)));
        let first = candidates.next()?;
        if first.matches(p) {
            return Some(first);
        }
        candidates.find(|f| !f.same_picture(first)).filter(|f| f.matches(p))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::encode::{Codes, Packet, Pixels, VideoEncoder};
    use crate::hevc_av1::{Hevc, HevcPlanes, Predecessor};
    use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, RateControlMode};
    use effectcraft_time::FrameRate;
    use std::sync::Arc;

    const FULL: usize = 64 * 32 * 3;

    fn movie() -> Hevc<'static> {
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
        output.codec.profile = CodecProfile::Main10;
        output.keyframe_interval = 6;
        let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
        Hevc::new(64, 32, FrameRate::FPS_25, &output, codes, 18, None).unwrap()
    }

    fn input(y: u16) -> Planes<u16> {
        Planes { y: vec![y; 64 * 32], u: vec![512; 32 * 16], v: vec![512; 32 * 16] }
    }

    #[test]
    fn interior_chroma_rejects_before_luma_but_a_collision_still_needs_every_word() {
        let bytes = Planes { y: vec![96u8; 2048], u: vec![128; 512], v: vec![128; 512] };
        let flat = Planes { y: vec![96u16; 2048], u: vec![128; 512], v: vec![128; 512] };
        let candidate = |q: &Planes<u16>| possible([&bytes.y, &bytes.u, &bytes.v], [&q.y, &q.u, &q.v]);
        let mut changed = flat.clone();
        for row in changed.v.chunks_exact_mut(32).skip(3).take(10) {
            row[4..28].fill(384);
        }
        assert!(!candidate(&changed));
        assert!(Probe::read(&flat) != Probe::read(&changed));
        changed.v.clone_from(&flat.v);
        changed.v[510] ^= 1;
        assert!(candidate(&changed));
        assert!(Probe::read(&flat) == Probe::read(&changed));
        let frame = Frame420::Bits8(bytes);
        assert!(!same_main(&frame, &changed));
        assert!(!same_deep(&flat, &changed));
        assert!(same_main(&frame, &flat));
        assert!(same_deep(&flat, &flat.clone()));
    }

    #[test]
    fn alternating_fresh_inputs_fit_two_pictures_and_still_charge_every_packet() {
        let encoder = movie();
        let mut cache = GopCache::new(encoder.enc.config(), 18).unwrap();
        let budget = 2 * FULL + 6;
        for i in 0..6 {
            let p = input(if i % 2 == 0 { 96 } else { 800 });
            let packet = Packet { data: vec![i as u8], key: i == 0, cto: 0 };
            if i == 5 {
                assert!(!cache.remember(HevcPlanes::Borrowed(&p), &packet, budget - 1, None, Predecessor::Unchecked));
            }
            assert!(cache.remember(HevcPlanes::Borrowed(&p), &packet, budget, None, Predecessor::Unchecked));
            assert!(cache.frames[i].same_picture(&cache.frames[i % 2]));
        }
        let renewed = Arc::new(input(96));
        let owner = still::Source::Deep(Arc::downgrade(&renewed));
        assert!(cache.known_hit(6, &owner).is_none());
        assert!(cache.frames[0].matches(&renewed));
        cache.hit(0, Some(owner.clone()));
        assert!(cache.known_hit(7, &owner).is_none());
        let hit = cache.known_hit(8, &owner).unwrap();
        assert_eq!(hit.data, cache.frames[2].packet.data);
        assert!(!hit.key);
        cache.frames.truncate(2);
        assert!(cache.known_hit(8, &owner).is_none());
    }

    #[test]
    fn colliding_probes_share_only_exact_patches() {
        let encoder = movie();
        let mut cache = GopCache::new(encoder.enc.config(), 18).unwrap();
        let base = input(96);
        // At the final slot, two other patches plus the immediate
        // predecessor all have the same edge and midpoint samples.
        for (i, pulse) in [0, 1, 2, 3, 4, 1].into_iter().enumerate() {
            let mut p = base.clone();
            p.v[17] += pulse;
            assert!(Probe::read(&base) == Probe::read(&p));
            let packet = Packet { data: vec![i as u8], key: i == 0, cto: 0 };
            assert!(cache.remember(HevcPlanes::Borrowed(&p), &packet, 3 * FULL, None, Predecessor::Unchecked));
            assert!(cache.frames[i].matches(&p));
        }
        assert!(cache.frames[1].same_picture(&cache.frames[5]));
        assert!(!cache.frames[1].same_picture(&cache.frames[4]));
    }

    #[test]
    fn replay_then_an_unsampled_chroma_edit_matches_continuous_encoding() {
        let mut trial = movie();
        let mut reference = craft_video::hevc::Encoder::new(trial.enc.config().clone()).unwrap();
        let mut tight = GopCache::new(trial.enc.config(), 18).unwrap();
        for i in 0..18 {
            let mut p = input(if i % 2 == 0 { 96 } else { 800 });
            p.v[17] ^= u16::from(i == 17);
            let frame = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 64, uv_stride: 32 };
            let expected = reference.encode(&frame).unwrap();
            let p = Arc::new(p);
            let packets = trial.encode(&Pixels::Hevc10(Arc::clone(&p)), i).unwrap();
            let [actual] = packets.as_slice() else { panic!("expected a single picture") };
            assert_eq!((&actual.data, actual.key, actual.cto), (&expected.data, expected.keyframe, 0), "picture {i}");
            if i < 6 {
                // Force the same admission pressure as a long UHD group.
                assert!(tight.remember(HevcPlanes::Shared(&p), actual, 2 * FULL + FULL / 2, None, Predecessor::Unchecked));
                if i == 5 {
                    std::mem::swap(trial.gop.as_mut().unwrap(), &mut tight);
                }
            }
        }
        assert_eq!(trial.enc.last_reconstruction(), reference.last_reconstruction());
        let p = input(96);
        let next = craft_video::hevc::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: 64, uv_stride: 32 };
        // One complete hit, then five reconstructed inputs and one changed picture.
        assert_eq!(trial.enc.encode(&next).unwrap().pts, 12);
    }
}
