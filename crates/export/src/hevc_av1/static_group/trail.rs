//! One live picture plus reversible changes between consecutive inputs.
//! A block holds the samples on the other side of its transition. Moving
//! backward must visit transitions in reverse order when edits overlap.

use std::sync::Arc;

use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;

use crate::reuse::Reservation;

const WORDS: usize = 32;
const MAX_BYTES: usize = 4 << 20;

struct Block {
    plane: usize,
    offset: usize,
    samples: [u16; WORDS],
}

impl Block {
    fn swap(&mut self, picture: &mut Planes<u16>) {
        let plane = match self.plane {
            0 => &mut picture.y,
            1 => &mut picture.u,
            _ => &mut picture.v,
        };
        let tail = &mut plane[self.offset..];
        let n = tail.len().min(WORDS);
        tail[..n].swap_with_slice(&mut self.samples[..n]);
    }
}

pub(super) struct Trail {
    blocks: Vec<Block>,
    limit: usize,
    // End of the changes into each ordinal. The key has no changes.
    ends: Vec<usize>,
    _room: Arc<dyn MemoryHolder>,
}

/// Decline likely dense changes before reserving or scanning the whole
/// picture. This sample can only reject work. It cannot authorize a hit.
pub(super) fn dense(base: &Planes<u16>, frame: &Frame420) -> bool {
    fn many<T: Copy + Into<u16>>(a: &[u16], b: &[T]) -> bool {
        if a.len() != b.len() || a.len() < 4096 {
            return a.len() != b.len();
        }
        a.iter().zip(b).step_by(a.len() / 32).filter(|(x, y)| **x != Into::<u16>::into(**y)).nth(15).is_some()
    }
    match frame {
        Frame420::Bits8(p) => many(&base.y, &p.y),
        Frame420::Bits10(p) => many(&base.y, &p.y),
    }
}

impl Trail {
    pub(super) fn new(base: &Planes<u16>, interval: usize, budget: Option<usize>) -> Option<Self> {
        let max_per_frame = [base.y.len(), base.u.len(), base.v.len()].into_iter().map(|n| n.div_ceil(WORDS)).sum::<usize>();
        let offsets = interval.checked_mul(size_of::<usize>())?;
        let room = budget.unwrap_or(MAX_BYTES).min(MAX_BYTES).checked_sub(offsets)?;
        let limit = (room / size_of::<Block>()).min(max_per_frame.checked_mul(interval.checked_sub(1)?)?);
        if limit == 0 {
            return None;
        }
        let reservation = Reservation::admit(offsets + limit * size_of::<Block>(), budget)?;
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(limit).ok()?;
        Some(Self { blocks, limit, ends: vec![0; interval], _room: reservation })
    }

    /// Stage new samples first. A refusal discards this entire candidate
    /// without changing scratch or the encoder's input.
    pub(super) fn record(&mut self, ordinal: usize, picture: &mut Planes<u16>, frame: &Frame420) -> Option<()> {
        let start = self.blocks.len();
        match frame {
            Frame420::Bits8(p) => self.collect(picture, p)?,
            Frame420::Bits10(p) => self.collect(picture, p)?,
        }
        for block in &mut self.blocks[start..] {
            block.swap(picture);
        }
        self.hold(ordinal);
        Some(())
    }

    fn collect<T: Copy + Into<u16>>(&mut self, old: &Planes<u16>, new: &Planes<T>) -> Option<()> {
        let planes = [(&old.y, &new.y), (&old.u, &new.u), (&old.v, &new.v)];
        for (plane, (a, b)) in planes.into_iter().enumerate() {
            if a.len() != b.len() {
                return None;
            }
            for (i, (before, after)) in a.chunks(WORDS).zip(b.chunks(WORDS)).enumerate() {
                if before.iter().zip(after).all(|(&x, &y)| x == Into::<u16>::into(y)) {
                    continue;
                }
                if self.blocks.len() == self.limit {
                    return None;
                }
                let mut samples = [0; WORDS];
                for (dst, &src) in samples.iter_mut().zip(after) {
                    *dst = src.into();
                }
                self.blocks.push(Block { plane, offset: i * WORDS, samples });
            }
        }
        Some(())
    }

    pub(super) fn hold(&mut self, ordinal: usize) {
        self.ends[ordinal] = self.blocks.len();
    }

    pub(super) fn rewind(&mut self, picture: &mut Planes<u16>, from: usize) {
        for block in self.blocks[..self.ends[from]].iter_mut().rev() {
            block.swap(picture);
        }
    }

    /// True only when the expected input actually moves. An unchanged
    /// submission cannot prove equality across a nonempty transition.
    pub(super) fn advance(&mut self, picture: &mut Planes<u16>, ordinal: usize) -> bool {
        let start = self.ends[ordinal - 1];
        let end = self.ends[ordinal];
        for block in &mut self.blocks[start..end] {
            block.swap(picture);
        }
        start != end
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn partial_reservation_refuses_a_late_block_without_mutating_the_witness() {
        let mut picture = Planes { y: vec![32u16; 65], u: vec![128; 17], v: vec![128; 17] };
        let original = picture.clone();
        let mut changed = picture.clone();
        changed.y[0] += 1;
        changed.v[16] -= 1;
        let one_block = 2 * size_of::<usize>() + size_of::<Block>();
        let mut trail = Trail::new(&picture, 2, Some(one_block)).unwrap();
        assert!(trail.record(1, &mut picture, &Frame420::Bits10(changed)).is_none());
        assert_eq!(picture, original);
    }
}
