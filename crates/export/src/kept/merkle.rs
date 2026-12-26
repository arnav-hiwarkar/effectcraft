//! A group names its ordered picture closures. The action that encodes it
//! also names the stream. Neither node vouches for a cache entry's files.

use std::ops::Range;

use crate::lattice::{NodeId, Unit};

use super::{DiskCache, Grid, Hash128, JobRenderer, MAX_FRAMES, Piece, ReadFiles, Stream};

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

    pub(super) fn memo(self, stream: &Stream) -> Option<Memo> {
        let groups = self.total.div_ceil(self.interval);
        if groups > MAX_ACTIONS {
            return None;
        }
        // The renderer reads LUT stamps while computing frame keys, even
        // for dependencies that might leave no trace in a render's log.
        // Cover nested comps too, without duplicating the effect registry.
        let effects = |layer: &effectcraft_project::Layer| layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled));
        if stream.cx.project.comps().any(|(_, comp)| comp.layers.iter().any(effects)) {
            return None;
        }
        Some(Memo { fixed: self, generation: stream.kept.cache.drop_generation(), keys: vec![None; groups as usize] })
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
}

impl Memo {
    /// Outer None asks for a fresh walk. A planned unknown stays unknown.
    pub(super) fn lookup(&self, frames: &Range<u64>, files: &ReadFiles, cache: &DiskCache) -> Option<Option<u128>> {
        let key = *self.keys.get(self.fixed.index(frames)?)?;
        if !files.is_complete() || files.is_partial() || files.is_unkeyed() || !files.is_empty() || cache.drop_generation() != self.generation {
            return None;
        }
        Some(key)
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
        let mut memo = Memo { fixed, generation: cache.drop_generation(), keys: vec![None; seed.len().div_ceil(width)] };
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
