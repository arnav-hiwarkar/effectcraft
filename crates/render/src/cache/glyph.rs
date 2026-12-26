//! Host-resident text masks shared by frame workers and GPU layer preparation.
//! The caller has already evaluated the text and recorded its font and expression reads.
//! Only the deterministic path rasterization is reusable here.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use effectcraft_raster::Mask;

use super::{CachedPixels, LayerCache, ReadFiles};

pub(super) struct Glyph {
    proof: Box<[u64]>,
    mask: Arc<Mask>,
}

impl Glyph {
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.proof.as_ref()) + self.mask.data.capacity() * size_of::<f32>() + size_of::<Self>() + size_of::<Mask>()
    }

    pub(super) fn free(&self) -> bool {
        Arc::strong_count(&self.mask) == 1
    }
}

impl LayerCache {
    pub(crate) fn glyph_mask(&self, proof: Vec<u64>, draw: impl FnOnce() -> Mask) -> Arc<Mask> {
        let mut address = DefaultHasher::new();
        "glyph coverage".hash(&mut address);
        proof.hash(&mut address);
        self.glyph_at(address.finish(), proof, draw)
    }

    fn glyph_at(&self, key: u64, proof: Vec<u64>, draw: impl FnOnce() -> Mask) -> Arc<Mask> {
        // No layer hit or miss here. Those statistics count whole layer requests.
        // A hash collision must neither promote a different entry nor serve its pixels.
        if let Ok(mut g) = self.inner.lock()
            && let Some(entry) = g.map.get(&key)
            && let CachedPixels::Glyph(glyph) = &entry.pixels
            && glyph.proof.as_ref() == proof.as_slice()
        {
            let mask = glyph.mask.clone();
            g.clock += 1;
            let now = g.clock;
            g.touch(key, now);
            return mask;
        }

        let start = web_time::Instant::now();
        let mask = Arc::new(draw());
        if !self.gated() {
            let glyph = Glyph { proof: proof.into_boxed_slice(), mask: mask.clone() };
            // A concurrent winner may be unrelated. Always paint our own result on a miss.
            self.insert_pixels(key, CachedPixels::Glyph(Arc::new(glyph)), &Arc::new(ReadFiles::default()), Some(start.elapsed()));
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colliding_outline_cannot_paint_another_glyph_or_displace_it() {
        let cache = LayerCache::new(1 << 20);
        let a = cache.glyph_at(0, vec![1], || Mask::new(5, 7, 0.75));
        let b = cache.glyph_at(0, vec![2], || Mask::new(5, 7, 0.25));
        assert_ne!(a.data, b.data);
        let again = cache.glyph_at(0, vec![1], || Mask::new(5, 7, 0.75));
        assert!(Arc::ptr_eq(&a, &again));
        assert!(cache.stats().bytes >= std::mem::size_of_val(a.data.as_slice()) + size_of::<u64>());
        cache.clear();
        let cold = cache.glyph_at(0, vec![1], || Mask::new(5, 7, 0.75));
        assert!(!Arc::ptr_eq(&a, &cold));
    }
}
