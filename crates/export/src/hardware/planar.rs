//! A retained planar slot is useful only while we can prove what it contains.
//! Retained slots use weak identities. An in-flight pipe write instead
//! owns the immutable source until the writer gives back its credit.

use super::{Arc, Frame420, Pixels, Weak};

/// A packed, immutable I420 picture for an asynchronous software encoder.
/// Only the exporter can construct one. It never retains a GPU mapping.
#[derive(Clone)]
pub struct SharedI420(Arc<Pixels>);

/// A non-owning identity for exact comparisons across a bounded group.
/// Holding this token alone cannot keep the plane allocations alive.
pub struct WeakI420(Identity);

impl WeakI420 {
    pub fn matches(&self, current: &SharedI420) -> bool {
        Identity::new(&current.0).is_some_and(|input| self.0.same(&input))
    }
}

impl SharedI420 {
    pub(super) fn new(pixels: &Arc<Pixels>, width: u32, height: u32) -> Option<Self> {
        let planes = Self::packed(pixels)?;
        // An oversized recycled allocation must not exceed the staging
        // budget when it outlives the producer.
        if !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || !planes.fits(width, height)
            || [&planes.y, &planes.u, &planes.v].iter().any(|p| p.capacity() != p.len())
        {
            return None;
        }
        Some(Self(Arc::clone(pixels)))
    }

    fn packed(pixels: &Pixels) -> Option<&effectcraft_raster::yuv::Planes<u8>> {
        let frame = match pixels {
            Pixels::Yuv420(_, frame) => frame,
            Pixels::Held420(frame) => frame.as_ref(),
            _ => return None,
        };
        let Frame420::Bits8(planes) = frame else { return None };
        Some(planes)
    }

    pub fn downgrade(&self) -> Option<WeakI420> {
        Identity::new(&self.0).map(WeakI420)
    }

    /// A positive result proves identical immutable Y, U and V storage.
    /// Different owners can still have equal samples.
    pub fn same_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || matches!((&*self.0, &*other.0), (Pixels::Held420(a), Pixels::Held420(b)) if Arc::ptr_eq(a, b))
    }

    /// Y, U and V in display row order, with no row padding.
    pub fn planes(&self) -> Option<[&[u8]; 3]> {
        let p = Self::packed(&self.0)?;
        Some([&p.y, &p.u, &p.v])
    }
}

pub(super) enum Identity {
    Packed(Weak<Pixels>),
    Held(Weak<Frame420>),
}

impl Identity {
    pub(super) fn new(pixels: &Arc<Pixels>) -> Option<Self> {
        if !matches!(packed(pixels), Some(Frame420::Bits8(_))) {
            return None;
        }
        Self::any_depth(pixels)
    }

    pub(super) fn any_depth(pixels: &Arc<Pixels>) -> Option<Self> {
        match pixels.as_ref() {
            Pixels::Yuv420(..) => Some(Self::Packed(Arc::downgrade(pixels))),
            Pixels::Held420(frame) => Some(Self::Held(Arc::downgrade(frame))),
            _ => None,
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Packed(a), Self::Packed(b)) => a.ptr_eq(b),
            (Self::Held(a), Self::Held(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

/// Unlike the two rotating software slots, a bridge retains the immediately
/// preceding pipe picture. Release the upgraded owner before calling it.
#[derive(Default)]
pub(super) struct Live {
    pub last: Option<(u64, Identity)>,
    compare: super::PackedComparison,
}

impl Live {
    pub(super) fn source(&mut self, input: &Identity, pixels: &Pixels, index: u64) -> Option<u64> {
        let (source, prior) = self.last.as_ref()?;
        if source.checked_add(1)? != index {
            return None;
        }
        if prior.same(input) {
            return Some(*source);
        }
        let next = packed(pixels)?;
        let equal = match prior {
            Identity::Packed(old) => self.compare.equal_planes(packed(old.upgrade()?.as_ref())?, next),
            Identity::Held(old) => self.compare.equal_planes(old.upgrade()?.as_ref(), next),
        };
        equal.then_some(*source)
    }
}

#[derive(Default)]
pub(super) struct Pair([Option<(u64, Identity)>; 2]);

pub(super) struct Patch<'a> {
    pub source: u64,
    pub planes: [(usize, &'a [u8]); 3],
    pub saved: u64,
}

fn packed(pixels: &Pixels) -> Option<&Frame420> {
    match pixels {
        Pixels::Yuv420(_, frame) => Some(frame),
        Pixels::Held420(frame) => Some(frame.as_ref()),
        _ => None,
    }
}

// Bound the number of writes even for highly fragmented edits. Dense motion
// with both ends changed costs just two block comparisons per large plane.
fn middle<'a>(old: &[u8], new: &'a [u8]) -> (usize, &'a [u8]) {
    const BLOCK: usize = 4096;
    let mut start = 0;
    let mut end = new.len();
    while start < end {
        let next = (start + BLOCK).min(end);
        if old[start..next] != new[start..next] {
            break;
        }
        start = next;
    }
    while end - start > BLOCK && old[end - BLOCK..end] == new[end - BLOCK..end] {
        end -= BLOCK;
    }
    (start, &new[start..end])
}

impl Pair {
    fn occupant(&self, index: u64) -> Option<(u64, &Identity)> {
        let (source, prior) = self.0[(index % 2) as usize].as_ref()?;
        // Unshared submissions may have overwritten a slot without recording
        // an identity. Never compare against an earlier rotation.
        (*source == index.checked_sub(2)?).then_some((*source, prior))
    }

    pub(super) fn source(&self, input: &Identity, index: u64) -> Option<u64> {
        let (source, prior) = self.occupant(index)?;
        prior.same(input).then_some(source)
    }

    // Return only slices of the new picture. An old lease is never kept
    // alive across a blocking wait for the helper's slot or packet credit.
    pub(super) fn patch<'a>(&self, pixels: &'a Pixels, index: u64, w: u32, h: u32) -> Option<Patch<'a>> {
        let (source, prior) = self.occupant(index)?;
        let (old_pixels, old_frame);
        let old = match prior {
            Identity::Packed(p) => {
                old_pixels = p.upgrade()?;
                packed(&old_pixels)?
            }
            Identity::Held(p) => {
                old_frame = p.upgrade()?;
                old_frame.as_ref()
            }
        };
        let new = packed(pixels)?;
        if (w | h) & 1 != 0 || !old.fits(w, h) || !new.fits(w, h) {
            return None;
        }
        let (Frame420::Bits8(a), Frame420::Bits8(b)) = (old, new) else { return None };
        let planes = [middle(&a.y, &b.y), middle(&a.u, &b.u), middle(&a.v, &b.v)];
        let saved = b.y.len() + b.u.len() + b.v.len() - planes.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        (saved > 0).then_some(Patch { source, planes, saved: saved as u64 })
    }

    pub(super) fn record(&mut self, input: Identity, index: u64) {
        self.0[(index % 2) as usize] = Some((index, input));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_raster::yuv::{Planes, Yuv420};

    #[test]
    fn main10_repeats_require_live_planes_and_all_chroma_bits() {
        let frame = Arc::new(Frame420::Bits10(Planes { y: vec![513; 4096], u: vec![512; 1024], v: vec![511; 1024] }));
        let held = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        let mut live = Live { last: Some((8, Identity::any_depth(&held).unwrap())), ..Live::default() };
        drop(held);
        let equal = Arc::new(Pixels::Held420(Arc::new(frame.as_ref().clone())));
        let identity = Identity::any_depth(&equal).unwrap();
        assert_eq!(live.source(&identity, &equal, 9), Some(8));
        assert!(live.source(&identity, &equal, 10).is_none());
        let mut changed = frame.as_ref().clone();
        let Frame420::Bits10(p) = &mut changed else { panic!("expected 10-bit planes") };
        p.v[888] ^= 1;
        let pulse = Arc::new(Pixels::Held420(Arc::new(changed)));
        assert!(live.source(&Identity::any_depth(&pulse).unwrap(), &pulse, 9).is_none());
        let same = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        assert_eq!(live.source(&Identity::any_depth(&same).unwrap(), &same, 9), Some(8));
        let old = Arc::downgrade(&frame);
        drop(same);
        drop(frame);
        assert!(old.upgrade().is_none());
        assert!(live.source(&identity, &equal, 9).is_none());
    }

    #[test]
    fn pending_pipe_write_keeps_exact_planes_when_the_producer_changes_its_last_chroma_sample() {
        let mut frame = Arc::new(Frame420::Bits8(Planes { y: vec![32; 4096], u: vec![90; 1024], v: vec![150; 1024] }));
        let original = Arc::downgrade(&frame);
        let held = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        let lease = SharedI420::new(&held, 64, 64).unwrap();
        let Frame420::Bits8(planes) = frame.as_ref() else { panic!("expected 8-bit planes") };
        for (actual, expected) in lease.planes().unwrap().into_iter().zip([&planes.y, &planes.u, &planes.v]) {
            assert!(std::ptr::eq(actual, expected.as_slice()));
        }
        let identity = lease.downgrade().unwrap();
        let other = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        assert!(identity.matches(&SharedI420::new(&other, 64, 64).unwrap()));
        assert!(lease.same_storage(&SharedI420::new(&other, 64, 64).unwrap()));
        drop(other);
        drop(held);
        let Frame420::Bits8(now) = Arc::make_mut(&mut frame) else { panic!("expected 8-bit planes") };
        now.v[1023] += 1;
        assert_ne!(lease.planes().unwrap()[2][1023], now.v[1023]);
        let edited = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        assert!(!lease.same_storage(&SharedI420::new(&edited, 64, 64).unwrap()));
        assert!(original.upgrade().is_some());
        drop(lease);
        assert!(original.upgrade().is_none());
        assert!(!identity.matches(&SharedI420::new(&edited, 64, 64).unwrap()));
    }

    #[test]
    fn pipe_requires_tight_eight_bit_input_inside_the_slot_budget() {
        let lease = |frame| SharedI420::new(&Arc::new(Pixels::Yuv420(Yuv420::default(), frame)), 64, 64);
        let mut planes = Planes { y: vec![32; 4096], u: vec![90; 1024], v: vec![150; 1024] };
        assert!(lease(Frame420::Bits8(planes.clone())).is_some());
        planes.u.pop();
        assert!(lease(Frame420::Bits8(planes.clone())).is_none());
        planes.u.push(90);
        planes.v.reserve(1);
        assert!(lease(Frame420::Bits8(planes)).is_none());
        assert!(lease(Frame420::Bits10(Planes { y: vec![128; 4096], u: vec![360; 1024], v: vec![600; 1024] })).is_none());
        assert!(SharedI420::new(&Arc::new(Pixels::Rgba(vec![0; 16384])), 64, 64).is_none());
    }

    #[test]
    fn mixed_shared_and_staged_inputs_follow_one_checked_hevc_clock() {
        use super::super::{BitDepth, Codes, Hardware, HardwareCodec, HardwareJob, HardwarePacket, HardwareRequest, Result, VideoEncoder};
        use craft_video::hevc;

        struct Writer {
            encoder: hevc::Encoder,
            config: Vec<u8>,
            original: Weak<Pixels>,
            queued: Vec<HardwarePacket>,
            next: i64,
        }
        impl HardwareJob for Writer {
            fn description(&self) -> String {
                "test".into()
            }
            fn on_hardware(&self) -> bool {
                false
            }
            fn codec_config(&self) -> &[u8] {
                &self.config
            }
            fn reorder(&self) -> u32 {
                0
            }
            fn accepts_shared_i420(&self) -> bool {
                true
            }
            fn submit_shared_i420(&mut self, picture: SharedI420) -> Result<()> {
                assert!(self.original.ptr_eq(&Arc::downgrade(&picture.0)));
                let [y, u, v] = picture.planes().unwrap();
                self.submit(y, u, v)
            }
            fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
                assert_eq!(v[1023], if self.next == 1 { 171 } else { 150 });
                let words = |p: &[u8]| p.iter().copied().map(u16::from).collect::<Vec<_>>();
                let frame = hevc::Frame { y: &words(y), u: &words(u), v: &words(v), y_stride: 64, uv_stride: 32 };
                let packet = self.encoder.encode(&frame).unwrap();
                let at = self.next * 1001;
                self.queued.push(HardwarePacket { data: packet.data, key: packet.keyframe, pts: at, dts: at });
                self.next += 1;
                Ok(())
            }
            fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
                Ok(self.queued.drain(..self.queued.len().saturating_sub(1)).collect())
            }
            fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
                Ok(std::mem::take(&mut self.queued))
            }
            fn reject(&mut self, why: &str) {
                panic!("{why}")
            }
        }

        let r = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: None,
            frames: 3,
            width: 64,
            height: 64,
            rate: [30000, 1001],
            bitrate_kbps: 1000,
            keyint: 2,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let mut cfg = hevc::EncoderConfig::new(64, 64, 30000, 1001);
        cfg.keyint = 2;
        cfg.profile = hevc::Profile::Main;
        (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (1, 1, 1);
        let encoder = hevc::Encoder::new(cfg).unwrap();
        let mut p = Planes { y: vec![32; 4096], u: vec![90; 1024], v: vec![150; 1024] };
        let shared = Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(p.clone())));
        p.v[1023] = 171;
        p.v.reserve(1);
        let staged = Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(p)));
        let job = Writer { config: encoder.hvcc(), encoder, original: Arc::downgrade(&shared), queued: Vec::new(), next: 0 };
        let mut hw = Hardware::new(Box::new(job), &r, Codes { primaries: 1, transfer: 1, matrix: 1 }, BitDepth::Bpc8).unwrap();
        assert!(hw.encode_shared(&shared, 1, None).is_err());
        let mut packets = Vec::new();
        for (i, picture) in [&shared, &staged, &shared].into_iter().enumerate() {
            packets.extend(hw.encode_shared(picture, i as u64, None).unwrap());
        }
        packets.extend(hw.flush().unwrap());
        assert_eq!(packets.len() as u64, r.frames);
        assert_eq!(hw.traffic.shared_i420.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.planar.load(std::sync::atomic::Ordering::Relaxed), r.frames);
        assert!(packets.iter().all(|packet| packet.cto == 0));
    }

    #[test]
    fn sparse_planes_reconstruct_disjoint_edits_and_release_the_old_picture() {
        let n = 258 * 130;
        let base = Planes { y: vec![32; n], u: vec![120; n / 4], v: vec![130; n / 4] };
        let old = Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(base.clone())));
        let mut pair = Pair::default();
        pair.record(Identity::new(&old).unwrap(), 1);
        let mut expected = base.clone();
        expected.y[n / 3] += 1;
        expected.y[n / 2] -= 1;
        expected.v[n / 4 - 1] += 1;
        let new = Pixels::Held420(Arc::new(Frame420::Bits8(expected.clone())));
        assert!(pair.patch(&new, 5, 258, 130).is_none());
        assert!(pair.patch(&new, 3, 256, 130).is_none());
        let patch = pair.patch(&new, 3, 258, 130).unwrap();
        assert_eq!(patch.source, 1);
        assert!(patch.planes[1].1.is_empty());
        drop(old);
        assert!(pair.patch(&new, 3, 258, 130).is_none());
        let mut got = base;
        let mut sent = 0;
        for (plane, (offset, bytes)) in [&mut got.y, &mut got.u, &mut got.v].into_iter().zip(patch.planes) {
            plane[offset..offset + bytes.len()].copy_from_slice(bytes);
            sent += bytes.len();
        }
        assert_eq!(patch.saved + sent as u64, (n * 3 / 2) as u64);
        assert_eq!(got, expected);
    }

    #[test]
    fn changed_allocation_needs_byte_evidence_for_every_omitted_span() {
        let picture = |value| {
            let p = Planes { y: vec![value; 4096], u: vec![value; 1024], v: vec![value; 1024] };
            Arc::new(Pixels::Held420(Arc::new(Frame420::Bits8(p))))
        };
        let mut pair = Pair::default();
        let old = picture(42);
        pair.record(Identity::new(&old).unwrap(), 0);
        assert!(pair.patch(&picture(43), 2, 64, 64).is_none());
        let equal = picture(42);
        assert!(pair.source(&Identity::new(&equal).unwrap(), 2).is_none());
        let patch = pair.patch(&equal, 2, 64, 64).unwrap();
        assert!(patch.planes.iter().all(|(_, bytes)| bytes.is_empty()));
    }

    #[test]
    fn overlapping_submissions_keep_the_packed_owner_until_both_writes_finish() {
        // Two concurrent submissions may refer to the very same packed
        // picture. Returning the first credit must not release the second.
        let frame = Frame420::Bits8(Planes { y: vec![16; 4], u: vec![81], v: vec![152] });
        let picture = Arc::new(Pixels::Yuv420(Yuv420::default(), frame));
        let first = SharedI420::new(&picture, 2, 2).unwrap();
        let next = SharedI420::new(&picture, 2, 2).unwrap();
        let weak = Arc::downgrade(&picture);
        let original = first.planes().unwrap();
        for (a, b) in original.into_iter().zip(next.planes().unwrap()) {
            assert!(std::ptr::eq(a, b));
        }
        drop(picture);
        drop(first);
        assert!(weak.upgrade().is_some());
        assert_eq!(next.planes().unwrap()[2], &[152]);
        drop(next);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn pipe_slots_exclude_malformed_deep_and_oversized_allocations() {
        let packed = |frame| Arc::new(Pixels::Yuv420(Yuv420::default(), frame));
        let mut p = Planes { y: vec![16; 4], u: vec![81], v: vec![152] };
        let valid = packed(Frame420::Bits8(p.clone()));
        assert!(SharedI420::new(&valid, 2, 2).is_some());
        assert!(SharedI420::new(&valid, 4, 2).is_none());
        let odd = packed(Frame420::Bits8(Planes { y: vec![16; 6], u: vec![81; 2], v: vec![152; 2] }));
        assert!(SharedI420::new(&odd, 3, 2).is_none());
        p.v.reserve(256);
        assert!(SharedI420::new(&packed(Frame420::Bits8(p)), 2, 2).is_none());
        let deep = packed(Frame420::Bits10(Planes { y: vec![64; 4], u: vec![324], v: vec![608] }));
        assert!(SharedI420::new(&deep, 2, 2).is_none());
    }

    #[test]
    fn alternating_pictures_require_the_exact_previous_generation() {
        let picture = || Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(Planes::default())));
        let (a, b) = (picture(), picture());
        let mut pair = Pair::default();
        for (i, input) in [&a, &b, &a, &b, &a].into_iter().enumerate() {
            let id = Identity::new(input).unwrap();
            let index = i as u64;
            assert_eq!(pair.source(&id, index), index.checked_sub(2));
            pair.record(id, index);
        }
        assert_eq!(pair.source(&Identity::new(&picture()).unwrap(), 5), None);
        // An ordinary upload at 5 replaced B. Do not accept its old identity at 7.
        assert_eq!(pair.source(&Identity::new(&b).unwrap(), 7), None);
        drop(a);
        assert_eq!(Arc::strong_count(&b), 1);
    }

    #[test]
    fn held_wrapper_can_change_but_chroma_mutation_breaks_identity() {
        let mut frame = Arc::new(Frame420::Bits8(Planes { y: vec![16; 4], u: vec![128], v: vec![128] }));
        let held = |f: &Arc<Frame420>| Identity::new(&Arc::new(Pixels::Held420(Arc::clone(f)))).unwrap();
        let mut pair = Pair::default();
        pair.record(held(&frame), 0);
        assert_eq!(pair.source(&held(&frame), 2), Some(0));
        let Frame420::Bits8(planes) = Arc::make_mut(&mut frame) else { panic!("expected 8-bit planes") };
        planes.v[0] += 1;
        assert_eq!(pair.source(&held(&frame), 2), None);
    }
}
