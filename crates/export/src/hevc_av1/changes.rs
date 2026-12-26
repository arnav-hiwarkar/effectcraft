//! Lossless differences against a group's first picture. No prediction chains.
//! New owners are compared even in spans omitted from storage. Only a late miss needs
//! to rebuild earlier pictures for the encoder's reference state.

use effectcraft_raster::yuv::Planes;

const WORDS: usize = 64;
struct Block {
    offset: usize,
    words: [u16; WORDS],
}

pub(super) struct Changes([Box<[Block]>; 3]);

/// Private to one prefix repair. Neither the base nor the previous patch can
/// move or be modified while the scratch picture refers to them.
#[derive(Default)]
pub(super) struct Scratch<'a> {
    previous: Option<(&'a Planes<u16>, &'a Changes)>,
    picture: Planes<u16>,
}

impl<'a> Scratch<'a> {
    pub(super) fn picture(&mut self, base: &'a Planes<u16>, next: &'a Changes) -> &Planes<u16> {
        if let Some((prior_base, prior)) = self.previous
            && std::ptr::eq(prior_base, base)
        {
            if std::ptr::eq(prior, next) {
                return &self.picture;
            }
            // Clear even blocks absent from the new patch. Every patch
            // describes a complete difference against the same first frame.
            let out = &mut self.picture;
            let planes = [(&base.y, &mut out.y), (&base.u, &mut out.u), (&base.v, &mut out.v)];
            for (blocks, (original, plane)) in prior.0.iter().zip(planes) {
                for block in blocks {
                    let end = (block.offset + WORDS).min(plane.len());
                    plane[block.offset..end].copy_from_slice(&original[block.offset..end]);
                }
            }
            next.apply(out);
        } else {
            next.restore(base, &mut self.picture);
        }
        self.previous = Some((base, next));
        &self.picture
    }
}

impl Changes {
    pub(super) fn between(base: &Planes<u16>, picture: &Planes<u16>, limit: usize) -> Option<Self> {
        let mut remaining = limit / size_of::<Block>();
        let mut plane = |old: &[u16], new: &[u16]| {
            if old.len() != new.len() {
                return None;
            }
            let mut blocks = Vec::new();
            for (i, (a, b)) in old.chunks(WORDS).zip(new.chunks(WORDS)).enumerate() {
                if a != b {
                    remaining = remaining.checked_sub(1)?;
                    let mut words = [0; WORDS];
                    words[..b.len()].copy_from_slice(b);
                    blocks.push(Block { offset: i * WORDS, words });
                }
            }
            Some(blocks.into_boxed_slice())
        };
        Some(Self([plane(&base.y, &picture.y)?, plane(&base.u, &picture.u)?, plane(&base.v, &picture.v)?]))
    }

    pub(super) fn bytes(&self) -> usize {
        self.0.iter().map(|blocks| std::mem::size_of_val(blocks.as_ref())).sum()
    }

    /// Test one changed block per affected plane before scanning the
    /// unchanged background. A positive answer still requires matches().
    pub(super) fn possible(&self, picture: &Planes<u16>) -> bool {
        self.0.iter().zip([&picture.y, &picture.u, &picture.v]).all(|(blocks, plane)| {
            let Some(first) = blocks.first() else { return true };
            let Some(tail) = plane.get(first.offset..) else { return false };
            let n = tail.len().min(WORDS);
            n != 0 && tail[..n] == first.words[..n]
        })
    }

    pub(super) fn matches(&self, base: &Planes<u16>, picture: &Planes<u16>) -> bool {
        self.0.iter().zip([(&base.y, &picture.y), (&base.u, &picture.u), (&base.v, &picture.v)]).all(|(blocks, (a, b))| {
            if a.len() != b.len() {
                return false;
            }
            let mut start = 0;
            for block in blocks {
                let offset = block.offset;
                let end = (offset + WORDS).min(b.len());
                if a[start..offset] != b[start..offset] || block.words[..end - offset] != b[offset..end] {
                    return false;
                }
                start = end;
            }
            a[start..] == b[start..]
        })
    }

    fn restore(&self, base: &Planes<u16>, output: &mut Planes<u16>) {
        output.y.clone_from(&base.y);
        output.u.clone_from(&base.u);
        output.v.clone_from(&base.v);
        self.apply(output);
    }

    fn apply(&self, output: &mut Planes<u16>) {
        for (blocks, plane) in self.0.iter().zip([&mut output.y, &mut output.u, &mut output.v]) {
            for block in blocks {
                let end = (block.offset + WORDS).min(plane.len());
                plane[block.offset..end].copy_from_slice(&block.words[..end - block.offset]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_undoes_disjoint_and_partial_blocks_and_reseeds_on_a_different_base() {
        let base = Planes { y: vec![64; 259], u: vec![512; 65], v: vec![512; 65] };
        let mut first = base.clone();
        first.y[0] += 1;
        first.y[258] += 1;
        first.u[64] -= 1;
        let mut second = base.clone();
        second.y[256] += 1;
        second.v[0] -= 1;
        let a = Changes::between(&base, &first, 1024).unwrap();
        let b = Changes::between(&base, &second, 1024).unwrap();
        let empty = Changes::between(&base, &base, 0).unwrap();
        let mut other = base.clone();
        other.y[128] += 1;
        let mut scratch = Scratch::default();
        for (delta, expected) in [(&a, &first), (&a, &first), (&b, &second), (&a, &first), (&empty, &base)] {
            assert_eq!(scratch.picture(&base, delta), expected);
        }
        // Same empty patch, but a new base differs outside every touched block.
        assert_eq!(scratch.picture(&other, &empty), &other);
        assert_eq!(scratch.picture(&base, &b), &second);
    }

    #[test]
    fn every_sample_and_the_last_short_block_participate() {
        let base = Planes { y: vec![64; 131], u: vec![512; 35], v: vec![512; 35] };
        let mut changed = base.clone();
        changed.y[130] += 1;
        changed.v[34] -= 1;
        let delta = Changes::between(&base, &changed, 1024).unwrap();
        assert!(Changes::between(&base, &changed, delta.bytes() - 1).is_none());
        let mut out = Planes::default();
        delta.restore(&base, &mut out);
        assert_eq!(out, changed);
        assert!(delta.matches(&base, &out));
        for i in 0..out.y.len() {
            out.y[i] ^= 1;
            assert!(!delta.matches(&base, &out));
            out.y[i] ^= 1;
        }
        out.u[0] += 1;
        assert!(!delta.matches(&base, &out));
        out.u[0] -= 1;
        out.v[34] += 1;
        assert!(!delta.matches(&base, &out));
    }
}
