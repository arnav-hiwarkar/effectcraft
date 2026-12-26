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
