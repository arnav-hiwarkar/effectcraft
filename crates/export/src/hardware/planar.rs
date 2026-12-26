//! A retained planar slot is useful only while we can prove what it contains.
//! Keep weak identities, never frame bytes or raw addresses.

use super::{Arc, Frame420, Pixels, Weak};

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
