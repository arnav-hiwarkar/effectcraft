//! Lossless differences against a group's first picture. No prediction chains.
//! A hit compares even the spans omitted from storage. Only a late miss needs
//! to rebuild earlier pictures for the encoder's reference state.

use effectcraft_raster::yuv::Planes;

const WORDS: usize = 64;
struct Block {
    offset: usize,
    words: [u16; WORDS],
}

pub(super) struct Changes([Box<[Block]>; 3]);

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

    pub(super) fn restore(&self, base: &Planes<u16>, output: &mut Planes<u16>) {
        output.y.clone_from(&base.y);
        output.u.clone_from(&base.u);
        output.v.clone_from(&base.v);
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
