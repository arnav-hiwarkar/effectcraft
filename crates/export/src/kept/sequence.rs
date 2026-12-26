//! A native sequence can have thousands of outputs for one encoded picture.
//! Hold one verified file, or a small set for a fully cached recurring PNG
//! timeline. Each destination still gets an independent write.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_render::memory::MemoryHolder;

use super::{Grid, MAX_FILE, MAX_PIECE, MAX_RECURRING_FILES, OutputFormat, Piece, Stream, lock};
use crate::reuse::Reservation;

pub(crate) struct RepeatFile {
    held: Option<File>,
    recurring: Option<Vec<File>>,
}

impl Default for RepeatFile {
    fn default() -> Self {
        Self { held: None, recurring: Some(Vec::new()) }
    }
}

struct File {
    key: u128,
    proof: usize,
    data: Vec<u8>,
    reservation: Arc<dyn MemoryHolder>,
}

/// All requested positions must name complete independent files. Never
/// infer a match from the endpoints, even across skipped destinations.
fn address(earlier: &HashMap<u64, Piece>, k: u64) -> Option<u128> {
    let Piece::Kept { start, end, key } = *earlier.get(&k)? else { return None };
    (start == k && end.checked_sub(start) == Some(1)).then_some(key)
}

impl File {
    fn read(stream: &Stream<'_, '_>, key: u128, room: usize) -> Option<Self> {
        let cx = stream.cx;
        let cache = stream.kept.cache;
        let bytes = cache.encoded_bytes(key)?;
        if bytes > MAX_FILE || cx.free_memory().is_some_and(|free| bytes > free / 2) {
            return None;
        }
        let limit = usize::try_from(bytes).ok()?.min(MAX_PIECE);
        if limit > room {
            return None;
        }
        let reservation = Reservation::admit(limit, cx.options.cache_budget)?;
        let (mut unit, sources) = cache.get_encoded_with_sources(key, bytes, 1, limit)?;
        let packet = unit.packets.pop()?;
        if packet.data.is_empty() || packet.data.capacity() > limit || !stream.kept.replay_valid_revision() {
            return None;
        }
        let proof = lock(&stream.kept.segments).retain(sources)?;
        Some(Self { key, proof, data: packet.data, reservation })
    }
}

impl RepeatFile {
    /// The preflight has already established a complete, stable CPU plan
    /// with frequent returns. Use only earlier-export addresses, never the
    /// same-job files that need a separate match against the writer's log.
    pub(crate) fn revisits(&mut self, stream: &Stream<'_, '_>, frames: &[u64], earlier: &HashMap<u64, Piece>) -> Option<Vec<&[u8]>> {
        let plan = stream.keys.get()?;
        if !plan.recurring_files || stream.cx.output.format != OutputFormat::PngSequence || frames.is_empty() {
            return None;
        }
        // On any failure release every reservation and retire this shortcut
        // for the stream. The ordinary reader can still salvage individual hits.
        let mut files = self.recurring.take()?;
        let cx = stream.cx;
        if !stream.can_repeat_files() || !cx.sound() || plan.on != cx.choice()?.renderer || !stream.kept.replay_valid_revision() {
            return None;
        }
        let mut room = cx.options.cache_budget.unwrap_or(MAX_PIECE).min(MAX_PIECE);
        for file in &files {
            room = room.checked_sub(file.reservation.bytes())?;
        }
        // Only open pictures actually requested, so skips cannot seed a slot.
        for &k in frames {
            let key = address(earlier, k)?;
            if files.iter().any(|file| file.key == key) {
                continue;
            }
            if files.len() >= MAX_RECURRING_FILES {
                return None;
            }
            let file = File::read(stream, key, room)?;
            room = room.checked_sub(file.reservation.bytes())?;
            files.push(file);
        }
        // Validate the retained source snapshots together after each progress
        // callback, even if a different cache entry now owns the same key.
        if !stream.kept.replay_valid() || !stream.can_repeat_files() {
            return None;
        }
        let files: &[File] = self.recurring.insert(files);
        frames
            .iter()
            .map(|&k| {
                let key = address(earlier, k)?;
                files.iter().find(|file| file.key == key).map(|file| file.data.as_slice())
            })
            .collect()
    }

    pub(crate) fn batch(&mut self, stream: &Stream<'_, '_>, frames: &[u64], earlier: &HashMap<u64, Piece>) -> Option<&[u8]> {
        let previous = self.held.take();
        let key = address(earlier, *frames.first()?)?;
        let cx = stream.cx;
        let plan = stream.keys.get()?;
        if stream.grid != Grid::Each
            || !cx.output.format.is_sequence()
            || cx.sink.is_some()
            || !cx.sound()
            || !stream.kept.replay_valid_revision()
            || !plan.frames.stable_inputs()
            || plan.on != cx.choice()?.renderer
            || frames.iter().skip(1).any(|&k| address(earlier, k) != Some(key))
        {
            return None;
        }
        let cache = stream.kept.cache;
        let file = if let Some(file) = previous.filter(|f| f.key == key) {
            // A progress callback can reload a source or purge the cache.
            // Never validate a held buffer against a replacement entry.
            if !lock(&stream.kept.segments).unchanged(file.proof, cache) {
                return None;
            }
            file
        } else {
            // A single moving picture should take the normal parallel path.
            if frames.len() == 1 && address(earlier, frames[0].checked_add(1)?) != Some(key) {
                return None;
            }
            File::read(stream, key, MAX_PIECE)?
        };
        Some(&self.held.insert(file).data)
    }
}
