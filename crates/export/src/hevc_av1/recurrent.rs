//! Recurrent inputs inside a single closed group. Sharing a retained input
//! does not imply matching references, packet bytes or display positions.

use super::{CachedFrame, GopCache, Planes, still};

/// A rejection filter only. Sample the edges and interior of each plane
/// without a full hash or a second pass over all unchanged samples.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Probe([[u16; 3]; 3]);

impl Probe {
    pub(super) fn read(p: &Planes<u16>) -> Self {
        Self([&p.y, &p.u, &p.v].map(|plane| {
            let at = |i| plane.get(i).copied().unwrap_or_default();
            [at(0), at(plane.len() / 2), at(plane.len().saturating_sub(1))]
        }))
    }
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
        let mut candidates = older.iter().rev().filter(|f| f.probe == probe && !f.same_picture(last));
        let first = candidates.next()?;
        if first.matches(p) {
            return Some(first);
        }
        candidates.find(|f| !f.same_picture(first)).filter(|f| f.matches(p))
    }
}
