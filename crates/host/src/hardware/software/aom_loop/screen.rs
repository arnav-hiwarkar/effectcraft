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

struct Phase {
    owner: Option<WeakI420>,
    patch: usize,
}

#[derive(Default)]
pub(super) struct Screens {
    base: Option<I420>,
    phases: Vec<Phase>,
    // Slot zero is the unmodified base. Multiple phases may refer to any slot.
    patches: Vec<Box<[Change]>>,
}

impl Screens {
    /// A replay probe never has to rebuild the picture. Compare the original
    /// gaps and the changed blocks, in plane order and at the original offsets.
    pub(super) fn matches(&self, index: usize, planes: [&[u8]; 3], owner: Option<&SharedI420>) -> bool {
        let (Some(phase), Some(base)) = (self.phases.get(index), self.base.as_ref()) else { return false };
        if phase.owner.as_ref().zip(owner).is_some_and(|(prior, current)| prior.matches(current)) {
            return true;
        }
        let mut changes = self.patches[phase.patch].iter().peekable();
        for (plane, (original, input)) in [&base.y, &base.u, &base.v].into_iter().zip(planes).enumerate() {
            if original.len() != input.len() {
                return false;
            }
            let mut at = 0;
            while let Some(change) = changes.next_if(|change| change.plane == plane) {
                let end = (change.offset + BLOCK).min(input.len());
                if original[at..change.offset] != input[at..change.offset] || change.data[..end - change.offset] != input[change.offset..end] {
                    return false;
                }
                at = end;
            }
            if original[at..] != input[at..] {
                return false;
            }
        }
        changes.next().is_none()
    }

    pub(super) fn remember(&mut self, [y, u, v]: [&[u8]; 3], owner: Option<&SharedI420>, left: &mut usize) -> bool {
        let identity = owner.and_then(SharedI420::downgrade);
        let size = y.len() + u.len() + v.len();
        let Some(base) = &self.base else {
            let Some(remaining) = left.checked_sub(size) else { return false };
            *left = remaining;
            self.base = Some(I420 { pts: 0, y: y.to_vec(), u: u.to_vec(), v: v.to_vec() });
            self.patches.push(Box::default());
            self.phases.push(Phase { owner: identity, patch: 0 });
            return true;
        };
        if (base.y.len(), base.u.len(), base.v.len()) != (y.len(), u.len(), v.len()) {
            return false;
        }
        if let Some(current) = owner
            && let Some(prior) = self.phases.iter().rev().find(|p| p.owner.as_ref().is_some_and(|old| old.matches(current)))
        {
            self.phases.push(Phase { owner: identity, patch: prior.patch });
            return true;
        }
        let limit = (*left).min(size / 8) / size_of::<Change>();
        let changed = || {
            [(&base.y, y), (&base.u, u), (&base.v, v)].into_iter().enumerate().flat_map(|(plane, (original, input))| {
                original.chunks(BLOCK).zip(input.chunks(BLOCK)).enumerate().filter_map(move |(i, (before, after))| {
                    (before != after).then_some((plane, i * BLOCK, after))
                })
            })
        };
        // Compare up to four recent distinct states during the counting
        // pass. The ordered list must match in length, location and contents.
        // A repeated state needs no free patch bytes, even for a new owner.
        let mut candidates: Vec<_> = (1..self.patches.len()).rev().take(4).collect();
        let mut count = 0;
        for (plane, offset, bytes) in changed() {
            candidates.retain(|&slot| {
                self.patches[slot].get(count).is_some_and(|c| c.plane == plane && c.offset == offset && &c.data[..bytes.len()] == bytes)
            });
            count += 1;
            if count > limit && candidates.is_empty() {
                return false;
            }
        }
        let slot = if count == 0 {
            0
        } else if let Some(slot) = candidates.into_iter().find(|&slot| self.patches[slot].len() == count) {
            slot
        } else {
            if count > limit {
                return false;
            }
            let mut patch = Vec::with_capacity(count);
            for (plane, offset, bytes) in changed() {
                let mut data = [0; BLOCK];
                data[..bytes.len()].copy_from_slice(bytes);
                patch.push(Change { plane, offset, data });
            }
            *left -= count * size_of::<Change>();
            self.patches.push(patch.into_boxed_slice());
            self.patches.len() - 1
        };
        self.phases.push(Phase { owner: identity, patch: slot });
        true
    }

    // Exchange twice even on a failed submission. The callback sees one
    // complete picture, with no extra full-size staging buffer.
    pub(super) fn visit<T>(&mut self, index: usize, consume: impl FnOnce(&I420) -> T) -> Option<T> {
        let base = self.base.as_mut()?;
        let patch = self.patches.get_mut(self.phases.get(index)?.patch)?;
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
