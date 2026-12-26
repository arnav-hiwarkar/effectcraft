//! Exact, bounded storage for the input proof of one closed AV1 group.
//! Every patch refers to the first frame. No dependency on a previous
//! match, renderer damage rectangle, animation hint or frame hash.

use super::{ExportError, I420, Result};

const BLOCK: usize = 128;

struct Patch {
    start: usize,
    bytes: [u8; BLOCK],
}

#[derive(Default)]
enum Plane {
    #[default]
    Base,
    Dense(Vec<u8>),
    Sparse(Box<[Patch]>),
}

impl Plane {
    fn record(base: &[u8], input: &[u8], left: &mut usize) -> Option<Self> {
        if base.len() != input.len() {
            return None;
        }
        if base == input {
            return Some(Self::Base);
        }
        // Count first so geometric vector growth cannot exceed the cap.
        // Stop as soon as neither savings nor admission are possible.
        let changes = || base.chunks(BLOCK).zip(input.chunks(BLOCK)).enumerate().filter(|(_, (a, b))| a != b);
        let limit = (*left).min(input.len()) / size_of::<Patch>();
        let count = changes().take(limit + 1).count();
        if count > limit {
            *left = left.checked_sub(input.len())?;
            return Some(Self::Dense(input.to_vec()));
        }
        *left -= count * size_of::<Patch>();
        let mut patches = Vec::with_capacity(count);
        for (i, (_, changed)) in changes() {
            let mut bytes = [0; BLOCK];
            bytes[..changed.len()].copy_from_slice(changed);
            patches.push(Patch { start: i * BLOCK, bytes });
        }
        Some(Self::Sparse(patches.into_boxed_slice()))
    }

    fn matches(&self, base: &[u8], input: &[u8]) -> bool {
        if base.len() != input.len() {
            return false;
        }
        match self {
            Self::Base => base == input,
            Self::Dense(bytes) => bytes == input,
            Self::Sparse(patches) => {
                let mut at = 0;
                for patch in patches.iter() {
                    let end = (patch.start + BLOCK).min(input.len());
                    if input[at..patch.start] != base[at..patch.start] || input[patch.start..end] != patch.bytes[..end - patch.start] {
                        return false;
                    }
                    at = end;
                }
                input[at..] == base[at..]
            }
        }
    }

    // Called in pairs only on a miss. Restore even when submission fails.
    fn exchange(&mut self, base: &mut Vec<u8>) {
        match self {
            Self::Base => {}
            Self::Dense(bytes) => std::mem::swap(base, bytes),
            Self::Sparse(patches) => {
                for patch in patches.iter_mut() {
                    let end = (patch.start + BLOCK).min(base.len());
                    base[patch.start..end].swap_with_slice(&mut patch.bytes[..end - patch.start]);
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Pictures {
    base: I420,
    distinct: Vec<[Plane; 3]>,
    // Adjacent holds share the previous entry, including its patches.
    order: Vec<usize>,
}

impl Pictures {
    pub(super) fn remember(&mut self, [y, u, v]: [&[u8]; 3], left: &mut usize) -> bool {
        let mut remaining = *left;
        let stored = if self.order.is_empty() {
            let Some(rest) = remaining.checked_sub(y.len() + u.len() + v.len()) else { return false };
            remaining = rest;
            self.base = I420 { pts: 0, y: y.to_vec(), u: u.to_vec(), v: v.to_vec() };
            [Plane::Base, Plane::Base, Plane::Base]
        } else {
            let last = self.order.len() - 1;
            if self.matches(last, [y, u, v]) {
                self.order.push(self.order[last]);
                return true;
            }
            let Some(y) = Plane::record(&self.base.y, y, &mut remaining) else { return false };
            let Some(u) = Plane::record(&self.base.u, u, &mut remaining) else { return false };
            let Some(v) = Plane::record(&self.base.v, v, &mut remaining) else { return false };
            [y, u, v]
        };
        if !self.order.is_empty() && stored.iter().all(|plane| matches!(plane, Plane::Base)) {
            self.order.push(0);
            return true;
        }
        *left = remaining;
        self.order.push(self.distinct.len());
        self.distinct.push(stored);
        true
    }

    pub(super) fn same_entry(&self, a: usize, b: usize) -> bool {
        matches!((self.order.get(a), self.order.get(b)), (Some(x), Some(y)) if x == y)
    }

    pub(super) fn matches(&self, index: usize, [y, u, v]: [&[u8]; 3]) -> bool {
        let Some([a, b, c]) = self.order.get(index).and_then(|&slot| self.distinct.get(slot)) else { return false };
        a.matches(&self.base.y, y) && b.matches(&self.base.u, u) && c.matches(&self.base.v, v)
    }

    pub(super) fn with_frame(&mut self, index: usize, submit: impl FnOnce(&I420) -> Result<()>) -> Result<()> {
        let Some([y, u, v]) = self.order.get(index).and_then(|&slot| self.distinct.get_mut(slot)) else {
            return Err(ExportError::Encode("missing libaom loop prefix".into()));
        };
        y.exchange(&mut self.base.y);
        u.exchange(&mut self.base.u);
        v.exchange(&mut self.base.v);
        let result = submit(&self.base);
        y.exchange(&mut self.base.y);
        u.exchange(&mut self.base.u);
        v.exchange(&mut self.base.v);
        result
    }
}
