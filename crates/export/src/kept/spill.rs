//! Move the in-memory prefix into a private, unnamed file once. Only MP4
//! with one packet per input frame enters this path.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{DiskCache, Open, ReadFiles, Stream, history};

#[cfg(unix)]
fn available(folder: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(folder).ok()?;
    let total = stat.f_blocks.checked_mul(stat.f_frsize)?;
    if total == 0 {
        return None;
    }
    stat.f_bavail.checked_mul(stat.f_frsize)?.checked_sub(effectcraft_render::disk_cache::disk_reserve(total))
}

#[cfg(not(unix))]
fn available(_: &Path) -> Option<u64> {
    None
}

// Bound the retained paths. The exact serialized list, including settled
// stamps, is checked at admission when those stamps become available.
pub(super) fn bounded(files: &ReadFiles) -> bool {
    files.files().iter().try_fold(history::MAX_LIST, |room, file| room.checked_sub(file.path.len())).is_some()
}

impl Open {
    fn migrate(&mut self, cache: &DiskCache, total: usize, space: fn(&Path) -> Option<u64>, owed: u64, stop: Option<&AtomicBool>) -> Option<history::Capture> {
        if !bounded(self.history.as_ref()?) {
            return None;
        }
        let mut capture = history::Capture::begin(cache, self.epoch?, total, owed, |dir| tempfile::tempfile_in(dir), space)?;
        for packet in std::mem::take(&mut self.packets) {
            if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return None;
            }
            capture = capture.append(cache, &packet.data, packet.key, packet.offset, packet.after)?;
        }
        Some(capture)
    }

    pub(super) fn append_history(&mut self, stream: &Stream, data: &[u8], key: bool, offset: i32, after: u32) -> Option<()> {
        let stop = stream.cx.job.options.stop;
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return None;
        }
        let cache = stream.kept.cache;
        if self.spill.is_none() {
            let owed = stream.cx.replacement_bytes(cache.folder())?;
            let expected = usize::try_from(stream.capture_frames(self.start)?).ok()?;
            self.spill = Some(self.migrate(cache, expected, available, owed, stop)?);
        }
        self.append_sample(cache, data, key, offset, after)
    }

    fn append_sample(&mut self, cache: &DiskCache, data: &[u8], key: bool, offset: i32, after: u32) -> Option<()> {
        let capture = self.spill.take()?;
        self.spill = Some(capture.append(cache, data, key, offset, after)?);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kept::{EncodedPacket, Grid};

    #[test]
    fn cancellation_or_a_missing_read_retires_the_whole_capture() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let start = || Open {
            epoch: Some(cache.history_epoch()),
            history: Some(ReadFiles::default()),
            packets: vec![EncodedPacket { data: vec![1; 13], key: true, offset: 0, after: 1 }],
            ..Open::default()
        };
        let mut stopped = start();
        assert!(stopped.migrate(&cache, 2, |_| Some(u64::MAX), 0, Some(&AtomicBool::new(true))).is_none());
        let mut open = start();
        open.spill = Some(open.migrate(&cache, 2, |_| Some(u64::MAX), 0, None).unwrap());
        assert!(!open.note_sources(None));
        open.refuse_history();
        assert!(!open.note_sources(Some(ReadFiles::default())));
        assert!(start().migrate(&cache, 2, |_| Some(u64::MAX), 0, None).is_some());
        assert!(!cache.has_encoded());
    }

    #[test]
    fn migration_keeps_the_prefix_and_appends_the_flush_packet_once() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let packet = EncodedPacket { data: vec![9; 123], key: true, offset: 1, after: 2 };
        let mut open = Open { epoch: Some(cache.history_epoch()), history: Some(ReadFiles::default()), packets: vec![packet.clone()], ..Open::default() };
        open.spill = open.migrate(&cache, 2, |_| Some(u64::MAX), 0, None);
        assert!(open.packets.is_empty());
        let after = open.after(Grid::Cuts(9), u64::MAX);
        open.append_sample(&cache, &[8; 67], false, -1, after).unwrap();
        let complete = open.spill.take().unwrap().finish(&cache, &open.history.unwrap(), std::time::SystemTime::now()).unwrap();
        assert!(complete.enqueue(&cache, 5));
        cache.flush();
        let unit = cache.get_encoded_with_limits(5, history::MAX_FILE, 2, 190).unwrap();
        assert_eq!(unit.packets, [packet, EncodedPacket { data: vec![8; 67], key: false, offset: -1, after: u32::MAX }]);
    }
}
