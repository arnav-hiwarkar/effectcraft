//! Optional in-memory reuse at the layer output → whole-step bytes edge.
//! Layer recipes and their read sets stay independent, even on an exact match.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use effectcraft_raster::{Bytes, Image};
use rayon::prelude::*;

use super::{Inner, LayerCache};

/// A bounded lookup hint for Bytes::new, which reads only the image.
/// Equal samples never establish equality. Only a candidate needs a full read.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct ByteHint(u64);

impl ByteHint {
    pub(super) fn new(img: &Image) -> Self {
        let mut hash = DefaultHasher::new();
        (img.width, img.height, img.data.len()).hash(&mut hash);
        // A flat stride can sample the same edge column on every row it visits.
        for y in [1, 3, 5, 7] {
            for x in [1, 3, 5, 7] {
                let pixel = img.get(i64::from(img.width) * x / 8, i64::from(img.height) * y / 8);
                pixel.map(f32::to_bits).hash(&mut hash);
            }
        }
        Self(hash.finish())
    }

    fn slot(self) -> usize {
        usize::from(self.0.to_le_bytes()[0])
    }
}

fn same_pixels(a: &Image, b: &Image) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    if a.width != b.width || a.height != b.height || a.data.len() != b.data.len() {
        return false;
    }
    const BLOCK: usize = 4096;
    a.data.par_chunks(BLOCK).zip(b.data.par_chunks(BLOCK)).all(|(left, right)| left.iter().zip(right).all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits)))
}

impl LayerCache {
    pub(super) fn shared_bytes(&self, id: ByteHint, img: &Image) -> Option<Arc<Bytes>> {
        let (source, bytes) = {
            let g = self.inner.lock().ok()?;
            let (found, key) = g.cas.as_ref()?.hints[id.slot()]?;
            if found != id {
                return None;
            }
            let entry = g.map.get(&key)?;
            (entry.pixels.layer()?.clone(), entry.whole.as_ref()?.as_ref()?.clone())
        };
        // The index is a hint. A key can leave and come back with new pixels.
        // Verify outside the lock, including signed zeros and NaN payloads.
        same_pixels(&source.img, img).then_some(bytes)
    }
}

pub(super) struct Policy {
    // Direct mapped and non-owning: eviction needs no reverse index.
    hints: [Option<(ByteHint, u64)>; 256],
    window: Option<u64>,
    rows: [[u8; 256]; 4],
    samples: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self { hints: [None; 256], window: None, rows: [[0; 256]; 4], samples: 0 }
    }
}

impl Policy {
    pub(super) fn publish(&mut self, id: ByteHint, key: u64) {
        self.hints[id.slot()] = Some((id, key));
    }

    // Count-Min over the already hashed layer keys. Only admission uses
    // estimates. Count a fill once and each hit once, excluding probes.
    fn columns(key: u64) -> [usize; 4] {
        let mixed = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let [a, b, c, d, ..] = (mixed ^ (mixed >> 32)).to_le_bytes();
        [a, b, c, d].map(usize::from)
    }

    pub(super) fn record(&mut self, key: u64) {
        self.samples += 1;
        if self.samples == 2560 {
            for counter in self.rows.iter_mut().flatten() {
                *counter >>= 1;
            }
            self.samples = 0;
        }
        for (row, col) in self.rows.iter_mut().zip(Self::columns(key)) {
            row[col] = row[col].saturating_add(1);
        }
    }

    fn frequency(&self, key: u64) -> u8 {
        self.rows.iter().zip(Self::columns(key)).map(|(row, col)| row[col]).min().unwrap_or_default()
    }

    pub(super) fn admit(&mut self, key: u64) {
        self.record(key);
        self.window = Some(key);
    }

    pub(super) fn remove(&mut self, key: u64) {
        if self.window == Some(key) {
            self.window = None;
        }
    }
}

impl Inner {
    /// Outside detected scans, the outgoing one-entry window competes with
    /// main LRU. Ties and any further pressure use the usual LRU low-water mark.
    pub(super) fn window_victim(&self) -> Option<u64> {
        let policy = self.cas.as_ref()?;
        let candidate = policy.window?;
        let victim = self.order.values().copied().find(|&k| k != candidate)?;
        match policy.frequency(candidate).cmp(&policy.frequency(victim)) {
            std::cmp::Ordering::Less => Some(candidate),
            std::cmp::Ordering::Greater => Some(victim),
            std::cmp::Ordering::Equal => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_effects::Buf;

    fn picture(img: Image) -> Arc<Buf> {
        Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 })
    }

    fn derive(cache: &LayerCache, key: u64, img: Image) -> Arc<Bytes> {
        let buf = picture(img);
        cache.insert(key, buf.clone(), Default::default());
        cache.get(key).unwrap();
        cache.bytes_of(key, &buf).unwrap()
    }

    #[test]
    fn identical_outputs_cut_off_conversion_only_when_enabled() {
        for enabled in [false, true] {
            let cache = LayerCache::with_cas(1 << 20, enabled);
            let old = derive(&cache, 1, Image::new(4, 4));
            let new = derive(&cache, 2, Image::new(4, 4));
            assert_eq!(Arc::ptr_eq(&old, &new), enabled);
            let (_, a) = cache.get(1).unwrap();
            let (_, b) = cache.get(2).unwrap();
            assert!(!Arc::ptr_eq(&a, &b), "each recipe retains its own reads");
            cache.clear();
            assert!(!Arc::ptr_eq(&new, &derive(&cache, 3, Image::new(4, 4))));
        }
    }

    #[test]
    fn stale_address_cannot_substitute_reshaped_or_changed_pixels() {
        let img = Image::new(96, 64);
        let id = ByteHint::new(&img);
        let mut changed = img.clone();
        changed.data[0][0] = -0.0;
        assert!(ByteHint::new(&changed) == id, "the changed channel falls between samples");
        let mut tail = img.clone();
        tail.set(95, 63, [1.0; 4]);
        assert!(ByteHint::new(&tail) == id);
        for other in [changed, tail, Image::new(64, 96)] {
            let cache = LayerCache::with_cas(1 << 20, true);
            let old = derive(&cache, 1, other);
            // Also force the reshaped image into the slot as a stale entry.
            cache.inner.lock().unwrap().cas.as_mut().unwrap().publish(id, 1);
            assert!(!Arc::ptr_eq(&old, &derive(&cache, 2, img.clone())));
        }
    }

    #[test]
    fn window_filters_scans_but_promotes_a_reused_candidate() {
        let bytes = 16 * size_of::<effectcraft_raster::Px>();
        let cache = LayerCache::with_cas(4 * bytes, true);
        let put = |key| {
            cache.insert(key, picture(Image::new(4, 4)), Default::default());
            assert!(cache.stats().bytes <= cache.budget());
        };
        put(1);
        for _ in 0..5 {
            cache.get(1).unwrap();
        }
        for key in 2..=24 {
            put(key);
        }
        assert!(cache.holds(1));
        assert!(!cache.holds(23));
        for _ in 0..10 {
            cache.get(24).unwrap();
        }
        put(25);
        assert!(cache.holds(24) && cache.holds(25));
        assert!(!cache.holds(1));
    }

    #[test]
    fn old_popularity_decays_even_after_saturation() {
        let mut policy = Policy::default();
        for _ in 0..1000 {
            policy.record(1);
        }
        assert!(policy.frequency(1) > policy.frequency(2));
        for _ in 0..30_000 {
            policy.record(2);
        }
        assert!(policy.frequency(1) < policy.frequency(2));
    }
}
