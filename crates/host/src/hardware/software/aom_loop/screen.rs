//! Retain one full screen and just the blocks that differ from it. A
//! cursor or animated badge can change every picture of a UHD group.
//! The same bytes prove equality and rebuild a prefix after a late miss.

use super::{I420, SharedI420};
use effectcraft_export::WeakI420;

const BLOCK: usize = 128;

struct Change {
    plane: usize,
    offset: usize,
    data: [u8; BLOCK],
}

impl Change {
    // The last block may be short for either luma or chroma.
    fn exchange(&mut self, frame: &mut I420) {
        let plane = &mut [&mut frame.y, &mut frame.u, &mut frame.v][self.plane];
        let count = BLOCK.min(plane.len() - self.offset);
        plane[self.offset..self.offset + count].swap_with_slice(&mut self.data[..count]);
    }
}

#[derive(Default)]
pub(super) struct Screens {
    base: Option<I420>,
    identities: Vec<Option<WeakI420>>,
    patches: Vec<Box<[Change]>>,
}

impl Screens {
    pub(super) fn same_owner(&self, index: usize, current: &SharedI420) -> bool {
        self.identities.get(index).and_then(Option::as_ref).is_some_and(|prior| prior.matches(current))
    }

    pub(super) fn remember(&mut self, [y, u, v]: [&[u8]; 3], owner: Option<&SharedI420>, left: &mut usize) -> bool {
        // Always retain the recoverable bytes as well. Even an identical
        // prefix must be encoded afresh if the end of this group differs.
        self.identities.push(owner.and_then(SharedI420::downgrade));
        let size = y.len() + u.len() + v.len();
        let Some(base) = &self.base else {
            let Some(remaining) = left.checked_sub(size) else { return false };
            *left = remaining;
            self.base = Some(I420 { pts: 0, y: y.to_vec(), u: u.to_vec(), v: v.to_vec() });
            return true;
        };
        if owner.is_some_and(|picture| self.same_owner(0, picture)) {
            self.patches.push(Box::default());
            return true;
        }
        // Stop scanning dense motion early. Count before allocating to
        // avoid growing an oversized table or charging only its used part.
        let limit = (*left).min(size / 8) / size_of::<Change>();
        let changed = || {
            [(&base.y, y), (&base.u, u), (&base.v, v)].into_iter().enumerate().flat_map(|(plane, (original, input))| {
                original
                    .chunks(BLOCK)
                    .zip(input.chunks(BLOCK))
                    .enumerate()
                    .filter_map(move |(i, (before, after))| (before != after).then_some((plane, i * BLOCK, after)))
            })
        };
        let count = changed().take(limit + 1).count();
        if count > limit {
            return false;
        }
        let mut patch = Vec::with_capacity(count);
        if count != 0 {
            for (plane, offset, bytes) in changed() {
                let mut data = [0; BLOCK];
                data[..bytes.len()].copy_from_slice(bytes);
                patch.push(Change { plane, offset, data });
            }
        }
        *left -= count * size_of::<Change>();
        self.patches.push(patch.into_boxed_slice());
        true
    }

    // Exchange twice even on a failed submission. The callback sees one
    // complete picture, with no extra full-size staging buffer.
    pub(super) fn visit<T>(&mut self, index: usize, consume: impl FnOnce(&I420) -> T) -> Option<T> {
        let base = self.base.as_mut()?;
        if index == 0 {
            return Some(consume(base));
        }
        let patch = self.patches.get_mut(index - 1)?;
        for change in patch.iter_mut() {
            change.exchange(base);
        }
        let result = consume(base);
        for change in patch.iter_mut() {
            change.exchange(base);
        }
        Some(result)
    }
}
