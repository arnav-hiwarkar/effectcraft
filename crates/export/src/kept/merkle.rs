//! A group names its ordered picture closures. The action that encodes it
//! also names the stream. Neither node vouches for a cache entry's files.

use std::ops::Range;

use crate::lattice::{NodeId, Unit};

use super::{DiskCache, FrameKeys, Grid, Hash128, JobRenderer, MAX_FRAMES, Piece, ReadFiles, Stream};

/// At most 2 MiB of optional addresses per candidate on 64-bit targets.
const MAX_ACTIONS: u64 = 1 << 16;

#[derive(Clone, Copy)]
pub(super) struct Fixed {
    interval: u64,
    total: u64,
    domain: Hash128,
}

impl Fixed {
    pub(super) fn new(stream: &Stream, on: JobRenderer) -> Option<Self> {
        let Grid::Every(interval) = stream.grid else { return None };
        // Even at interval one, bitrate debt survives the sync picture.
        if interval == 0 || stream.placed || stream.whole {
            return None;
        }
        let mut domain = Hash128::default();
        domain.write(b"export/independent-gop-action/v1");
        // The stream key includes the build, normalized module, codec's
        // initial description, effective rate and render settings.
        domain.write(&stream.key.to_le_bytes());
        domain.write_u64(interval);
        domain.write_u64(stream.per_frame as u64);
        domain.write_u64(match on {
            JobRenderer::Cpu => 0,
            JobRenderer::Gpu => 1,
        });
        Some(Self { interval, total: stream.total, domain })
    }

    fn end(self, start: u64) -> u64 {
        start.saturating_add(self.interval).min(self.total)
    }

    /// Never name a partial capture with the planned address of its group.
    pub(super) fn index(self, frames: &Range<u64>) -> Option<usize> {
        let count = frames.end.checked_sub(frames.start)?;
        if !(1..=MAX_FRAMES).contains(&count) || !frames.start.is_multiple_of(self.interval) || frames.end != self.end(frames.start) {
            return None;
        }
        usize::try_from(frames.start / self.interval).ok()
    }

    /// Position is deliberately absent. A repeated group can move, but
    /// changing the order, multiplicity or length changes its content node.
    pub(super) fn action(self, leaves: impl ExactSizeIterator<Item = Option<u128>>) -> Option<u128> {
        let count = leaves.len() as u64;
        if count == 0 || count > self.interval.min(MAX_FRAMES) {
            return None;
        }
        Some(NodeId::ordered(Unit::Gop, leaves)?.action(self.domain))
    }

    pub(super) fn memo(self, stream: &Stream, frames: &FrameKeys) -> Option<Memo> {
        let groups = self.total.div_ceil(self.interval);
        if groups > MAX_ACTIONS || !frames.stable_inputs() {
            return None;
        }
        Some(Memo { fixed: self, generation: stream.kept.cache.drop_generation(), keys: vec![None; groups as usize], ends: None })
    }

    pub(super) fn cut(self, frames: &[Option<u128>], have: &impl Fn(u128) -> bool, mut memo: Option<&mut Memo>) -> Vec<Piece> {
        // Keep each slot at its grid index, even across unknowns and misses.
        Stream::cut_by(Grid::Every(self.interval), self.total, 0, |start| {
            let end = self.end(start);
            let key = self.action(frames.get(start as usize..end as usize)?.iter().copied())?;
            if let Some(table) = &mut memo {
                *table.keys.get_mut((start / self.interval) as usize)? = Some(key);
            }
            have(key).then_some((end, key))
        })
    }
}

/// Only retained by this stream, alongside the renderer that supplied its
/// frame keys. Never caches the result of checking a disk entry.
pub(super) struct Memo {
    fixed: Fixed,
    generation: u64,
    keys: Vec<Option<u128>>,
    // Shot-relative intervals can have a short tail before every cut.
    ends: Option<Vec<u64>>,
}

impl Memo {
    pub(super) fn anchored(stream: &Stream, frames: &FrameKeys, edges: &[u64]) -> Option<Self> {
        let fixed = Fixed::new(stream, JobRenderer::Cpu)?;
        if !frames.stable_inputs() {
            return None;
        }
        let count: u64 = edges.windows(2).map(|w| (w[1] - w[0]).div_ceil(fixed.interval)).sum();
        // Include the extra end offsets within the same 2 MiB allowance.
        if count > MAX_ACTIONS / 2 {
            return None;
        }
        let mut keys = Vec::new();
        let mut ends = Vec::new();
        keys.try_reserve_exact(count as usize).ok()?;
        ends.try_reserve_exact(count as usize).ok()?;
        Some(Self { fixed, generation: stream.kept.cache.drop_generation(), keys, ends: Some(ends) })
    }

    pub(super) fn record_cut(&mut self, end: u64, key: Option<u128>) {
        if let Some(ends) = &mut self.ends {
            ends.push(end);
            self.keys.push(key);
        }
    }

    /// Outer None asks for a fresh walk. A planned unknown stays unknown.
    pub(super) fn lookup(&self, frames: &Range<u64>, files: &ReadFiles, cache: &DiskCache) -> Option<Option<u128>> {
        if !files.is_complete() || files.is_partial() || files.is_unkeyed() || !files.is_empty() {
            return None;
        }
        self.address(frames, cache)
    }

    /// A memoized address proves only the ordered picture keys. The reader
    /// still verifies the payload and source stamps on its sealed handle.
    pub(super) fn address(&self, frames: &Range<u64>, cache: &DiskCache) -> Option<Option<u128>> {
        if cache.drop_generation() != self.generation {
            return None;
        }
        let index = if let Some(ends) = &self.ends {
            let index = ends.binary_search(&frames.end).ok()?;
            let start = if index == 0 { 0 } else { ends[index - 1] };
            if start != frames.start {
                return None;
            }
            index
        } else {
            self.fixed.index(frames)?
        };
        self.keys.get(index).copied()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn repeat_dag_plans_match_ordered_picture_lists_even_after_unknowns() {
    use std::collections::{HashMap, HashSet};

    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    let seed = [Some(1), Some(2), Some(2), Some(1), Some(1), Some(2), Some(1)];
    for width in 1..=4 {
        let fixed = Fixed { interval: width as u64, total: seed.len() as u64, domain: Hash128::default() };
        // Model a prior export by the actual ordered slices it stored. No
        // digest or planner decides which slices the oracle considers equal.
        let stored: HashMap<_, _> = seed.chunks(width).map(|group| (group, fixed.action(group.iter().copied()).unwrap())).collect();
        let have: HashSet<_> = stored.values().copied().collect();
        let mut memo = Memo { fixed, generation: cache.drop_generation(), keys: vec![None; seed.len().div_ceil(width)], ends: None };
        // Exhaust every timeline over two known leaves and an unknown one.
        // This includes repeated and relocated groups, permutations, holes
        // and a short tail with the same prefix as a complete group.
        for mut code in 0..3usize.pow(seed.len() as u32) {
            let frames = seed.map(|_| {
                let leaf = [None, Some(1), Some(2)][code % 3];
                code /= 3;
                leaf
            });
            memo.keys.fill(None);
            let plan = fixed.cut(&frames, &|key| have.contains(&key), Some(&mut memo));
            let mut cursor = 0;
            for piece in plan {
                let range = piece.range();
                assert_eq!(range.start, cursor);
                assert!(range.end > cursor && range.end <= fixed.total);
                let actual = match piece {
                    Piece::Kept { key, .. } => {
                        assert!(fixed.index(&range).is_some());
                        Some(key)
                    }
                    Piece::Make { .. } | Piece::Again { .. } => None,
                };
                for start in (range.start..range.end).step_by(width) {
                    let end = (start + width as u64).min(fixed.total);
                    assert!(end <= range.end, "the planner split an independent group");
                    let group = &frames[start as usize..end as usize];
                    assert_eq!(actual, stored.get(group).copied(), "{frames:?} at {start} width {width}");
                    let writer = memo.lookup(&(start..end), &files, &cache).unwrap();
                    assert_eq!(writer, fixed.action(group.iter().copied()), "memo drift at {start} in {frames:?}");
                }
                cursor = range.end;
            }
            assert_eq!(cursor, fixed.total);
        }
        cache.drop_files(["reloaded"]);
        assert!(memo.lookup(&(0..width as u64), &files, &cache).is_none());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn shot_memo_never_names_a_shortened_capture_or_a_shifted_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    let fixed = Fixed { interval: 6, total: 18, domain: Hash128::default() };
    let mut memo = Memo { fixed, generation: cache.drop_generation(), keys: Vec::new(), ends: Some(Vec::new()) };
    for (end, key) in [(6, Some(1)), (9, None), (15, Some(2)), (18, Some(3))] {
        memo.record_cut(end, key);
    }
    for start in 0..18 {
        for end in start + 1..=18 {
            let expected = match (start, end) {
                (0, 6) => Some(Some(1)),
                (6, 9) => Some(None),
                (9, 15) => Some(Some(2)),
                (15, 18) => Some(Some(3)),
                _ => None,
            };
            assert_eq!(memo.lookup(&(start..end), &files, &cache), expected);
        }
    }
    cache.drop_files(["reloaded"]);
    assert!(memo.lookup(&(9..15), &files, &cache).is_none());
}
