//! Opt-in census of the places where vector artwork becomes coverage pixels.
//!
//! `EFFECTCRAFT_RASTER_CENSUS=1` counts, for text, shape layers and masks, how often an outline
//! is rasterised, at which sizes, and how often it was rasterised before. It only observes: no
//! cache, key or pixel depends on it. See `docs/raster-census.md` for how to read a report.

use std::collections::HashSet;
use std::fmt::{self, Debug, Write};
use std::hash::{DefaultHasher, Hasher};
use std::sync::{LazyLock, Mutex};

use effectcraft_geom::Mat3;

/// Identities remembered per set (8 bytes each, plus table overhead). Later new ones are
/// counted as untracked, never as repeats or as new.
const MAX_IDENTITIES: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Text,
    Shape,
    Mask,
}

const KINDS: [Kind; 3] = [Kind::Text, Kind::Shape, Kind::Mask];

#[derive(Default)]
struct Tally {
    rasters: u64,
    pixels: u64,
    largest: [u32; 2],
    /// The same outline, placement and size had been rasterised.
    exact: u64,
    exact_pixels: u64,
    /// The outline had been rasterised, but with another placement, scale or size.
    moved: u64,
    moved_pixels: u64,
    untracked: u64,
    outlines: HashSet<u64>,
    placed: HashSet<u64>,
}

impl Tally {
    fn add(&mut self, outline: u64, placed: u64, size: [u32; 2], limit: usize) {
        let area = |[w, h]: [u32; 2]| u64::from(w) * u64::from(h);
        let pixels = area(size);
        self.rasters += 1;
        self.pixels += pixels;
        if pixels > area(self.largest) {
            self.largest = size;
        }
        if self.placed.contains(&placed) {
            self.exact += 1;
            self.exact_pixels += pixels;
            return;
        }
        let known = self.outlines.contains(&outline);
        if self.placed.len() >= limit {
            self.untracked += 1;
            return;
        }
        self.placed.insert(placed);
        if known {
            self.moved += 1;
            self.moved_pixels += pixels;
        } else {
            self.outlines.insert(outline);
        }
    }
}

/// Hashes what is written to it. `Debug` prints every `f64` so that it reads back exactly, so
/// two values share a hash only when equal (or on a 64-bit collision).
struct HashWriter(DefaultHasher);

impl Write for HashWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

#[derive(Default)]
struct Census(Mutex<[Tally; 3]>);

impl Census {
    fn record(&self, kind: Kind, outline: &dyn Debug, matrix: &Mat3, finish: &dyn Debug, size: [u32; 2]) {
        let mut hash = HashWriter(DefaultHasher::new());
        // Writing to the hasher cannot fail.
        let _ = write!(hash, "{outline:?}");
        let id = hash.0.finish();
        let _ = write!(hash, "|{matrix:?}|{finish:?}|{size:?}");
        let mut tallies = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tallies[kind as usize].add(id, hash.0.finish(), size, MAX_IDENTITIES);
    }
}

impl fmt::Display for Census {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tallies = self.0.lock().unwrap_or_else(|e| e.into_inner());
        write!(f, "raster_census")?;
        for (kind, t) in KINDS.iter().zip(tallies.iter()) {
            let [w, h] = t.largest;
            write!(
                f,
                " | {kind:?} rasters={} pixels={} largest={w}x{h} outlines={} exact={} exact_pixels={} moved={} moved_pixels={} untracked={}",
                t.rasters,
                t.pixels,
                t.outlines.len(),
                t.exact,
                t.exact_pixels,
                t.moved,
                t.moved_pixels,
                t.untracked
            )?;
        }
        Ok(())
    }
}

static CENSUS: LazyLock<Option<Census>> = LazyLock::new(|| std::env::var_os("EFFECTCRAFT_RASTER_CENSUS").is_some_and(|v| v == "1").then(Census::default));

/// Count one rasterisation of `outline` (the geometry with everything that shapes it, but no
/// colour) into a `size` mask through `matrix`. `finish` is what else changes the mask (a blur).
pub(crate) fn record(kind: Kind, outline: &dyn Debug, matrix: &Mat3, finish: &dyn Debug, size: [u32; 2]) {
    if let Some(census) = &*CENSUS {
        census.record(kind, outline, matrix, finish, size);
    }
}

/// One line of totals for this process so far; `None` unless the census is on.
pub fn report() -> Option<String> {
    CENSUS.as_ref().map(Census::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_identities_past_the_limit_are_untracked_and_known_ones_still_repeat() {
        let mut t = Tally::default();
        t.add(1, 10, [4, 2], 2);
        t.add(1, 11, [2, 2], 2);
        t.add(2, 20, [8, 2], 2);
        t.add(1, 10, [4, 2], 2);
        assert_eq!((t.rasters, t.pixels, t.largest), (4, 36, [8, 2]));
        assert_eq!((t.exact, t.exact_pixels), (1, 8));
        assert_eq!((t.moved, t.moved_pixels), (1, 4));
        assert_eq!((t.untracked, t.outlines.len()), (1, 1));
    }
}
