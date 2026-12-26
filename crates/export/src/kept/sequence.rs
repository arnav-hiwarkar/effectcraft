//! A native sequence can have thousands of outputs for one encoded picture.
//! Keep at most one verified file across batches of that same stream. There
//! is no path aliasing: every destination still gets an independent write.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_render::memory::MemoryHolder;

use super::{Grid, MAX_FILE, MAX_PIECE, Piece, Stream, lock};
use crate::reuse::Reservation;

#[derive(Default)]
pub(crate) struct RepeatFile(Option<File>);

struct File {
    key: u128,
    proof: usize,
    data: Vec<u8>,
    _reservation: Arc<dyn MemoryHolder>,
}

/// All requested positions must name complete independent files. Never
/// infer a match from the endpoints, even across skipped destinations.
fn address(earlier: &HashMap<u64, Piece>, k: u64) -> Option<u128> {
    let Piece::Kept { start, end, key } = *earlier.get(&k)? else { return None };
    (start == k && end.checked_sub(start) == Some(1)).then_some(key)
}

impl RepeatFile {
    pub(crate) fn batch(&mut self, stream: &Stream<'_, '_>, frames: &[u64], earlier: &HashMap<u64, Piece>) -> Option<&[u8]> {
        let previous = self.0.take();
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
            let bytes = cache.encoded_bytes(key)?;
            if bytes > MAX_FILE || cx.free_memory().is_some_and(|free| bytes > free / 2) {
                return None;
            }
            let limit = usize::try_from(bytes).ok()?.min(MAX_PIECE);
            let reservation = Reservation::admit(limit, cx.options.cache_budget)?;
            let (mut unit, sources) = cache.get_encoded_with_sources(key, bytes, 1, limit)?;
            let packet = unit.packets.pop()?;
            if packet.data.is_empty() || packet.data.capacity() > limit || !stream.kept.replay_valid_revision() {
                return None;
            }
            let proof = lock(&stream.kept.segments).retain(sources)?;
            File { key, proof, data: packet.data, _reservation: reservation }
        };
        Some(&self.0.insert(file).data)
    }
}
