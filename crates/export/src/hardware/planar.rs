//! A retained planar slot is useful only while we can prove what it contains.
//! Repeat detection uses weak identities. A pipe submission independently
//! keeps the exact packed allocation alive through its last write.

use super::{Arc, Frame420, Pixels, Weak};

/// A tight, immutable 8-bit planar picture. Only the packed CPU variants
/// can cross a writer thread boundary. No renderer or device lease escapes.
pub struct SharedI420(Arc<Pixels>);

impl SharedI420 {
    fn packed(pixels: &Pixels) -> Option<&effectcraft_raster::yuv::Planes<u8>> {
        let frame = match pixels {
            Pixels::Yuv420(_, frame) => frame,
            Pixels::Held420(frame) => frame.as_ref(),
            _ => return None,
        };
        let Frame420::Bits8(planes) = frame else { return None };
        Some(planes)
    }

    pub(super) fn new(pixels: &Arc<Pixels>, width: u32, height: u32) -> Option<Self> {
        let p = Self::packed(pixels)?;
        // A small crop must not pin a larger recycled allocation outside
        // the original pipe slot budget. Use the copy path in that case.
        if !p.fits(width, height) || [&p.y, &p.u, &p.v].iter().any(|v| v.capacity() != v.len()) {
            return None;
        }
        Some(Self(Arc::clone(pixels)))
    }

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
        match pixels.as_ref() {
            Pixels::Yuv420(_, Frame420::Bits8(_)) => Some(Self::Packed(Arc::downgrade(pixels))),
            Pixels::Held420(frame) if matches!(frame.as_ref(), Frame420::Bits8(_)) => Some(Self::Held(Arc::downgrade(frame))),
            _ => None,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Packed(a), Self::Packed(b)) => a.ptr_eq(b),
            (Self::Held(a), Self::Held(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Pair([Option<(u64, Identity)>; 2]);

impl Pair {
    pub(super) fn source(&self, input: &Identity, index: u64) -> Option<u64> {
        let (source, prior) = self.0[(index % 2) as usize].as_ref()?;
        // Unshared or unsupported inputs can overwrite a slot without
        // recording an identity. Require the immediately preceding generation.
        (*source == index.checked_sub(2)? && prior.same(input)).then_some(*source)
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
    fn lending_keeps_the_original_planes_alive_and_isolates_later_mutations() {
        let mut frame = Arc::new(Frame420::Bits8(Planes { y: vec![16; 4], u: vec![81], v: vec![152] }));
        let picture = Arc::new(Pixels::Held420(Arc::clone(&frame)));
        let lease = SharedI420::new(&picture, 2, 2).unwrap();
        let Frame420::Bits8(original) = frame.as_ref() else { unreachable!() };
        let [y, u, v] = lease.planes().unwrap();
        assert_eq!([y.as_ptr(), u.as_ptr(), v.as_ptr()], [original.y.as_ptr(), original.u.as_ptr(), original.v.as_ptr()]);
        let weak = Arc::downgrade(&picture);
        drop(picture);
        let Frame420::Bits8(changed) = Arc::make_mut(&mut frame) else { unreachable!() };
        changed.v[0] ^= 1;
        assert_ne!(lease.planes().unwrap()[2], changed.v.as_slice());
        drop(lease);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn pipe_slots_exclude_malformed_deep_and_oversized_allocations() {
        let packed = |frame| Arc::new(Pixels::Yuv420(Yuv420::default(), frame));
        let mut p = Planes { y: vec![16; 4], u: vec![81], v: vec![152] };
        let valid = packed(Frame420::Bits8(p.clone()));
        assert!(SharedI420::new(&valid, 2, 2).is_some());
        assert!(SharedI420::new(&valid, 4, 2).is_none());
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
        let Frame420::Bits8(planes) = Arc::make_mut(&mut frame) else { unreachable!() };
        planes.v[0] += 1;
        assert_eq!(pair.source(&held(&frame), 2), None);
    }
}
