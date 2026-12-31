//! Host-resident text masks shared by frame workers and GPU layer preparation.
//! The caller has already evaluated the text and recorded its font and expression reads.
//! Only the deterministic path rasterization is reusable here.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use effectcraft_effects::Buf;
use effectcraft_raster::Mask;

use super::{CachedPixels, LayerCache, ReadFiles};

pub(super) struct Glyph {
    proof: Box<[u64]>,
    pixels: Pixels,
}

enum Pixels {
    Coverage(Arc<Mask>),
    Samples(Arc<Vec<u8>>),
    Plane(Arc<Buf>),
}

impl Glyph {
    pub(super) fn bytes(&self) -> usize {
        let storage = match &self.pixels {
            Pixels::Samples(bytes) => bytes.capacity() + size_of::<Vec<u8>>(),
            Pixels::Coverage(mask) => mask.data.capacity() * size_of::<f32>() + size_of::<Mask>(),
            Pixels::Plane(buf) => buf.img.data.capacity() * size_of::<effectcraft_raster::Px>() + size_of::<Buf>(),
        };
        std::mem::size_of_val(self.proof.as_ref()) + size_of::<Self>() + storage
    }

    pub(super) fn free(&self) -> bool {
        match &self.pixels {
            Pixels::Samples(bytes) => Arc::strong_count(bytes) == 1,
            Pixels::Coverage(mask) => Arc::strong_count(mask) == 1,
            Pixels::Plane(buf) => Arc::strong_count(buf) == 1,
        }
    }
}

fn address(kind: &str, proof: &[u64]) -> u64 {
    let mut h = DefaultHasher::new();
    kind.hash(&mut h);
    proof.hash(&mut h);
    h.finish()
}

impl LayerCache {
    pub(crate) fn fill_samples(&self, proof: Vec<u64>, draw: impl FnOnce() -> Vec<u8>) -> Arc<Vec<u8>> {
        self.glyph_at(address("fill samples", &proof), proof, draw, Pixels::Samples, |p| match p {
            Pixels::Samples(bytes) => Some(bytes),
            _ => None,
        })
    }

    pub(crate) fn glyph_mask(&self, proof: Vec<u64>, draw: impl FnOnce() -> Mask) -> Arc<Mask> {
        self.mask_at(address("glyph coverage", &proof), proof, draw)
    }

    fn mask_at(&self, key: u64, proof: Vec<u64>, draw: impl FnOnce() -> Mask) -> Arc<Mask> {
        self.glyph_at(key, proof, draw, Pixels::Coverage, |p| match p {
            Pixels::Coverage(mask) => Some(mask),
            Pixels::Plane(_) | Pixels::Samples(_) => None,
        })
    }

    pub(crate) fn glyph_plane(&self, proof: Vec<u64>, draw: impl FnOnce() -> Buf) -> Arc<Buf> {
        self.glyph_at(address("glyph plane", &proof), proof, draw, Pixels::Plane, |p| match p {
            Pixels::Plane(buf) => Some(buf),
            Pixels::Coverage(_) | Pixels::Samples(_) => None,
        })
    }

    fn glyph_at<T>(&self, key: u64, proof: Vec<u64>, draw: impl FnOnce() -> T, wrap: fn(Arc<T>) -> Pixels, read: fn(&Pixels) -> Option<&Arc<T>>) -> Arc<T> {
        // No layer hit or miss here. Those statistics count whole layer requests.
        // A hash collision must neither promote a different entry nor serve its pixels.
        if let Ok(mut g) = self.inner.lock()
            && let Some(entry) = g.map.get(&key)
            && let CachedPixels::Glyph(glyph) = &entry.pixels
            && glyph.proof.as_ref() == proof.as_slice()
            && let Some(found) = read(&glyph.pixels)
        {
            let pixels = found.clone();
            g.clock += 1;
            let now = g.clock;
            g.touch(key, now);
            return pixels;
        }

        let start = web_time::Instant::now();
        let pixels = Arc::new(draw());
        if !self.gated() {
            let glyph = Arc::new(Glyph { proof: proof.into_boxed_slice(), pixels: wrap(pixels.clone()) });
            // Concurrent workers should converge on the same upload allocation, but only
            // after proving that the winner actually painted this plane.
            let prior = self.insert_pixels(key, CachedPixels::Glyph(glyph.clone()), &Arc::new(ReadFiles::default()), Some(start.elapsed()));
            if let Some((CachedPixels::Glyph(winner), _)) = prior
                && winner.proof == glyph.proof
                && let Some(found) = read(&winner.pixels)
            {
                return found.clone();
            }
        }
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interleaved_plane_miss_adopts_the_first_upload_allocation() {
        let cache = LayerCache::new(1 << 20);
        let mut first = None;
        let late = cache.glyph_plane(vec![1], || {
            first = Some(cache.glyph_plane(vec![1], Buf::default));
            Buf::default()
        });
        assert!(Arc::ptr_eq(&first.unwrap(), &late));
    }

    #[test]
    fn a_colliding_outline_cannot_paint_another_glyph_or_displace_it() {
        let cache = LayerCache::new(1 << 20);
        let a = cache.mask_at(0, vec![1], || Mask::new(5, 7, 0.75));
        let b = cache.mask_at(0, vec![2], || Mask::new(5, 7, 0.25));
        assert_ne!(a.data, b.data);
        let again = cache.mask_at(0, vec![1], || Mask::new(5, 7, 0.75));
        assert!(Arc::ptr_eq(&a, &again));
        assert!(cache.stats().bytes >= std::mem::size_of_val(a.data.as_slice()) + size_of::<u64>());
        cache.clear();
        let cold = cache.mask_at(0, vec![1], || Mask::new(5, 7, 0.75));
        assert!(!Arc::ptr_eq(&a, &cold));
    }
}
