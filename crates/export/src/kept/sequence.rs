//! A native sequence can have thousands of outputs for one encoded picture.
//! Keep a verified hold or a small recurring set within the same byte limit.
//! Every destination still gets an independent write.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_render::memory::MemoryHolder;

use super::{Grid, MAX_FILE, MAX_PIECE, MAX_RECURRING_FILES, Piece, Stream, lock};
use crate::reuse::Reservation;

#[derive(Default)]
pub(crate) struct RepeatFile {
    files: Vec<File>,
    declined: bool,
}

struct File {
    key: u128,
    proof: usize,
    data: Vec<u8>,
    reservation: Arc<dyn MemoryHolder>,
}

impl File {
    fn load(stream: &Stream<'_, '_>, key: u128, retained: usize) -> Option<Self> {
        let cache = stream.kept.cache;
        let bytes = cache.encoded_bytes(key)?;
        if bytes > MAX_FILE || stream.cx.free_memory().is_some_and(|free| bytes.saturating_add(retained as u64) > free / 2) {
            return None;
        }
        let limit = usize::try_from(bytes).ok()?.min(MAX_PIECE);
        let budget = stream.cx.options.cache_budget.unwrap_or(MAX_PIECE).min(MAX_PIECE);
        let reservation = Reservation::admit(limit, Some(budget.checked_sub(retained)?))?;
        let (mut unit, sources) = cache.get_encoded_with_sources(key, bytes, 1, limit)?;
        let packet = unit.packets.pop()?;
        if packet.data.is_empty() || packet.data.capacity() > limit || !stream.kept.replay_valid_revision() {
            return None;
        }
        let proof = lock(&stream.kept.segments).retain(sources)?;
        Some(File { key, proof, data: packet.data, reservation })
    }
}

/// All requested positions must name complete independent files. Never
/// infer a match from the endpoints, even across skipped destinations.
fn address(earlier: &HashMap<u64, Piece>, k: u64) -> Option<u128> {
    let Piece::Kept { start, end, key } = *earlier.get(&k)? else { return None };
    (start == k && end.checked_sub(start) == Some(1)).then_some(key)
}

impl RepeatFile {
    pub(crate) fn batch(&mut self, stream: &Stream<'_, '_>, frames: &[u64], earlier: &HashMap<u64, Piece>) -> Option<Vec<&[u8]>> {
        if frames.is_empty() {
            return Some(Vec::new());
        }
        let mut files = std::mem::take(&mut self.files);
        let first = address(earlier, *frames.first()?)?;
        let cx = stream.cx;
        let plan = stream.keys.get()?;
        if stream.grid != Grid::Each
            || !cx.output.format.is_sequence()
            || cx.sink.is_some()
            || !cx.sound()
            || !stream.kept.replay_valid_revision()
            || !plan.frames.stable_inputs()
            || plan.on != cx.choice()?.renderer
        {
            return None;
        }
        let recurring = plan.recurring_files && !self.declined && stream.can_repeat_files();
        if !recurring {
            files.retain(|file| file.key == first);
            if frames.iter().skip(1).any(|&k| address(earlier, k) != Some(first)) {
                return None;
            }
            // A single moving picture should take the normal parallel path.
            if files.is_empty() && frames.len() == 1 && address(earlier, frames[0].checked_add(1)?) != Some(first) {
                return None;
            }
        }
        let Some(slots) = Self::prepare(&mut files, stream, frames, earlier) else {
            // A failed reservation or invalid entry releases the entire set and
            // disables further multi-file attempts. Ordinary reads can still hit.
            self.declined |= recurring;
            return None;
        };
        self.files = files;
        let files = &self.files;
        Some(slots.into_iter().map(|slot| files[slot].data.as_slice()).collect())
    }

    fn prepare(files: &mut Vec<File>, stream: &Stream<'_, '_>, frames: &[u64], earlier: &HashMap<u64, Piece>) -> Option<Vec<usize>> {
        let mut slots = Vec::with_capacity(frames.len());
        let mut checked = [None; MAX_RECURRING_FILES];
        for &k in frames {
            let key = address(earlier, k)?;
            let slot = if let Some(slot) = files.iter().position(|file| file.key == key) {
                // A progress callback can reload a source or purge the cache.
                // Never validate a held buffer against a replacement entry.
                let proof = files[slot].proof;
                if !checked.contains(&Some(proof)) && !lock(&stream.kept.segments).unchanged(proof, stream.kept.cache) {
                    return None;
                }
                slot
            } else {
                if files.len() == MAX_RECURRING_FILES {
                    return None;
                }
                let retained = files.iter().map(|file| file.reservation.bytes()).sum();
                files.push(File::load(stream, key, retained)?);
                files.len() - 1
            };
            // Different poses may share one exact, retained source snapshot.
            checked[slot] = Some(files[slot].proof);
            slots.push(slot);
        }
        Some(slots)
    }
}
