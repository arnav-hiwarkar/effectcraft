//! Bounds shared by capture and replay of one complete, rate-controlled MP4 history.
//! The disk representation is the ordinary sealed encoded entry.

/// The entire sealed file, including source records, packet headers and checksum.
pub const MAX_FILE: u64 = 1 << 30;
/// Serialized dependency list including its count.
pub const MAX_LIST: usize = 1 << 20;
/// Payload of one video sample.
pub const MAX_PACKET: usize = 64 << 20;
/// A single stream with one video sample per frame.
pub const MAX_PACKETS: usize = 1 << 16;

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::{CHECKSUM_SEED, DiskCache, EntryFiles, FORMAT_ENCODED_FILES, Kind, MAX_ENTRY_BYTES, Payload, checksum_extend, encoded_writer, entry_files};
use crate::reads::{FileStamp, ReadFiles};

/// Capture and queue at most one private history per cache. The low bit is
/// occupied through publication, even while the job is off the queue. Higher
/// bits change on purge. This token owns neither the cache nor its queue.
struct Lease {
    slot: Arc<AtomicU64>,
    epoch: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.slot.fetch_and(!1, Ordering::Release);
    }
}

/// Take this snapshot before rendering, even if a history starts in RAM.
#[derive(Clone, Copy)]
pub struct Epoch {
    generation: u64,
    since: u64,
}

impl DiskCache {
    pub fn history_epoch(&self) -> Epoch {
        Epoch { generation: self.history_slot.load(Ordering::Acquire) & !1, since: self.drop_generation() }
    }
}

/// One private unnamed file. Dropping a capture, including on any failed
/// append, closes it. No stage can be enqueued from an incomplete prefix.
pub struct Capture {
    file: File,
    expected: usize,
    count: usize,
    data: usize,
    sum: u64,
    since: u64,
    space: fn(&Path) -> Option<u64>,
    granted: u64,
    owed: u64,
    lease: Lease,
}

impl Capture {
    /// `open` supplies a fresh, private, unnamed file in the cache folder.
    /// `space` reports available bytes after leaving the volume's reserve.
    /// Leave another `owed` bytes for replacing the old destination.
    pub fn begin(
        cache: &DiskCache,
        epoch: Epoch,
        expected: usize,
        owed: u64,
        open: impl FnOnce(&Path) -> io::Result<File>,
        space: fn(&Path) -> Option<u64>,
    ) -> Option<Self> {
        if !(1..=MAX_PACKETS).contains(&expected) || !cache.accepts_writes() {
            return None;
        }
        let slot = cache.history_slot.clone();
        slot.compare_exchange(epoch.generation, epoch.generation | 1, Ordering::AcqRel, Ordering::Acquire).ok()?;
        let lease = Lease { slot, epoch: epoch.generation | 1 };
        let file = open(cache.folder()).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return None;
        }
        Some(Self { file, expected, count: 0, data: 0, sum: CHECKSUM_SEED, since: epoch.since, space, granted: 0, owed, lease })
    }

    fn current(&self, cache: &DiskCache) -> bool {
        Arc::ptr_eq(&self.lease.slot, &cache.history_slot) && self.lease.slot.load(Ordering::Acquire) == self.lease.epoch
    }

    fn records(&self) -> u64 {
        (self.data + 13 * self.count) as u64
    }

    // Do not evict anything to make space. The private file and the entire
    // exclusive stage must fit alongside existing entries. Available space
    // samples already exclude the records which were written earlier.
    fn fits(&self, cache: &DiskCache, records: u64, sealed: u64, remaining: u64) -> bool {
        let limit = cache.limit_bytes();
        self.current(cache)
            && cache.accepts_writes()
            && sealed <= MAX_FILE.min(limit / 4)
            && cache.index.lock().is_ok_and(|index| limit.saturating_sub(index.total()) >= records + sealed)
            && (self.space)(cache.folder()).and_then(|free| free.checked_sub(self.owed)).is_some_and(|free| free >= remaining)
    }

    // Amortize volume queries across small packets. Grant at most another
    // 4 MiB, falling back to the exact request near a limit.
    fn admit(&mut self, cache: &DiskCache, end: u64) -> Option<()> {
        if !self.current(cache) || end + 40 > cache.limit_bytes() / 4 {
            return None;
        }
        if end > self.granted {
            let fits = |n| self.fits(cache, n, n + 40, n - self.records() + n + 40);
            self.granted = [end + (4 << 20), end].into_iter().find(|&n| fits(n))?;
        }
        Some(())
    }

    /// Append one mux sample, consuming the entire capture on refusal. Packet
    /// order, composition offsets and flush sentinels are preserved.
    pub fn append(mut self, cache: &DiskCache, data: &[u8], key: bool, offset: i32, after: u32) -> Option<Self> {
        if self.count >= self.expected || (self.count == 0 && !key) || data.is_empty() || data.len() > MAX_PACKET {
            return None;
        }
        let total = self.data.checked_add(data.len())?;
        if total.checked_add(16 * (self.count + 1))? > MAX_ENTRY_BYTES {
            return None;
        }
        self.admit(cache, self.records() + 13 + data.len() as u64)?;
        let mut header = [0; 13];
        header[..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
        header[4] = u8::from(key);
        header[5..9].copy_from_slice(&offset.to_le_bytes());
        header[9..].copy_from_slice(&after.to_le_bytes());
        self.file.write_all(&header).ok()?;
        self.file.write_all(data).ok()?;
        self.sum = checksum_extend(checksum_extend(self.sum, &header), data);
        self.count += 1;
        self.data = total;
        Some(self)
    }

    /// A complete, source-checked history may enter the normal encoded queue.
    pub fn finish(mut self, cache: &DiskCache, files: &ReadFiles, started: SystemTime) -> Option<Complete> {
        if self.count != self.expected
            || files.is_partial()
            || files.files().iter().any(|f| f.stamp == FileStamp::Missing || f.path.len() > entry_files::MAX_PATH_BYTES)
        {
            return None;
        }
        self.file.flush().ok()?;
        if self.file.metadata().ok()?.len() != self.records() {
            return None;
        }
        self.since = files.since().map_or(self.since, |since| self.since.min(since));
        let files = EntryFiles::of(files, None)?.settled(started)?;
        let mut list = 0usize;
        files
            .encode_parts(|part| {
                list = list.checked_add(part.len()).filter(|&n| n <= MAX_LIST).ok_or(())?;
                Ok::<_, ()>(())
            })
            .ok()?;
        let bytes = self.records() + list as u64 + 36;
        self.fits(cache, self.records(), bytes, bytes).then_some(Complete { capture: self, files, list, bytes })
    }
}

/// A private history eligible for the ordinary cache staging and rename path.
pub struct Complete {
    capture: Capture,
    pub(super) files: EntryFiles,
    list: usize,
    bytes: u64,
}

impl Complete {
    /// Actual sealed size, charged to the job before attempting queue admission.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(super) fn held(&self) -> usize {
        size_of::<Self>() + self.list + self.files.len() * size_of::<super::EntryFile>()
    }

    pub(super) fn current(&self, cache: &DiskCache) -> bool {
        self.capture.current(cache)
    }

    pub(super) fn count(&self) -> u32 {
        self.capture.count as u32
    }

    pub fn enqueue(self, cache: &DiskCache, key: u128) -> bool {
        let files = self.files.clone();
        let since = self.capture.since;
        cache.enqueue_format(Kind::Encoded, key, FORMAT_ENCODED_FILES, Payload::History(Box::new(self)), Some((&files, since)))
    }

    pub(super) fn ready(&self, cache: &DiskCache, remaining: u64) -> bool {
        self.capture.fits(cache, self.capture.records(), self.bytes, remaining)
            && self.files.unchanged(None)
            && cache.queue.0.lock().is_ok_and(|q| q.purges == 0 && !q.drops.stale(self.files.files().iter().map(|f| &f.path), self.capture.since))
    }

    pub(super) fn write(mut self, cache: &DiskCache, key: u128) {
        if self.ready(cache, self.bytes) {
            let payload = self.bytes as usize - 16;
            let history = &mut self;
            cache.stage_entry(Kind::Encoded, key, payload, move |size| encoded_writer::prepare_history(size, key, history, cache));
        }
    }

    /// Verify the privately captured bytes against the original sum before
    /// sealing. Never bless an altered file with a fresh envelope checksum.
    pub(super) fn copy(&mut self, scratch: &mut [u8], mut append: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        if scratch.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut remaining = self.capture.records() as usize;
        let file = &mut self.capture.file;
        file.rewind()?;
        let mut sum = CHECKSUM_SEED;
        while remaining > 0 {
            let n = remaining.min(scratch.len());
            file.read_exact(&mut scratch[..n])?;
            sum = checksum_extend(sum, &scratch[..n]);
            append(&scratch[..n])?;
            remaining -= n;
        }
        if file.read(&mut [0])? != 0 || self.capture.sum != sum {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_cache::{At, EncodedPacket, EncodedUnit, NO_MEMORY_OVER, encode_unit, seal_format};
    use crate::reads::ReadFile;

    fn begin(cache: &DiskCache, n: usize) -> Option<Capture> {
        Capture::begin(cache, cache.history_epoch(), n, 0, |dir| tempfile::tempfile_in(dir), |_| Some(u64::MAX))
    }

    fn history(cache: &DiskCache, byte: u8, files: &ReadFiles) -> Complete {
        begin(cache, 1).unwrap().append(cache, &[byte; 99], true, -7, u32::MAX).unwrap().finish(cache, files, SystemTime::now()).unwrap()
    }

    #[test]
    fn crossing_chunk_boundaries_matches_the_original_entry_and_holds_the_lease_until_publication() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let packets = vec![
            EncodedPacket { data: vec![5; (1 << 16) - 15], key: true, offset: 2, after: 3 },
            EncodedPacket { data: vec![42; (1 << 16) + 7], key: false, offset: -1, after: 4 },
            EncodedPacket { data: vec![11; 5], key: true, offset: 0, after: u32::MAX },
        ];
        let mut capture = begin(&cache, packets.len()).unwrap();
        for p in &packets {
            capture = capture.append(&cache, &p.data, p.key, p.offset, p.after).unwrap();
        }
        let key = 77u128;
        let unit = EncodedUnit { packets };
        let mut payload = vec![0; 4];
        payload.extend_from_slice(&key.to_le_bytes());
        encode_unit(&mut payload, unit.clone());
        let expected = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &payload);
        let history = capture.finish(&cache, &ReadFiles::default(), SystemTime::now()).unwrap();
        assert_eq!(history.bytes(), expected.len() as u64);
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let busy = observed.clone();
        let weak = Arc::downgrade(&cache);
        *cache.hook.lock().unwrap() = Some(Arc::new(move |at| {
            if at == At::WriteBeforePublish {
                busy.store(begin(&weak.upgrade().unwrap(), 1).is_none(), Ordering::Relaxed);
            }
        }));
        assert!(history.enqueue(&cache, key));
        cache.flush();
        assert!(observed.load(Ordering::Relaxed));
        assert!(begin(&cache, 1).is_some());
        assert_eq!(std::fs::read(cache.path(Kind::Encoded, key)).unwrap(), expected);
        assert_eq!(cache.get_encoded_with_limits(key, MAX_FILE, 3, unit.len()), Some(unit));
    }

    #[test]
    fn incomplete_invalid_and_unfunded_captures_release_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let files = ReadFiles::default();
        assert!(begin(&cache, MAX_PACKETS + 1).is_none());
        let first = |n| begin(&cache, n).unwrap().append(&cache, &[7], true, 0, 1).unwrap();
        assert!(first(2).finish(&cache, &files, SystemTime::now()).is_none());
        assert!(first(1).append(&cache, &[8], false, 0, 2).is_none());
        assert!(begin(&cache, 1).unwrap().append(&cache, &[7], false, 0, 1).is_none());
        assert!(begin(&cache, 1).unwrap().append(&cache, &[], true, 0, 1).is_none());
        let mut partial = ReadFiles::default();
        partial.mark_partial();
        assert!(first(1).finish(&cache, &partial, SystemTime::now()).is_none());
        let attempt = |space: fn(&Path) -> Option<u64>, owed| {
            Capture::begin(&cache, cache.history_epoch(), 1, owed, |dir| tempfile::tempfile_in(dir), space)?.append(&cache, &[7; 128], true, 0, 1)
        };
        assert!(attempt(|_| None, 0).is_none());
        // Plenty for either file alone, short of the two together.
        assert!(attempt(|_| Some(200), 0).is_none());
        assert!(attempt(|_| Some(400), 100).is_none());
        assert!(attempt(|_| Some(400), 0).is_some());
        let complete = history(&cache, 1, &files);
        let limit = complete.bytes() * 4;
        drop(complete);
        cache.set_max_bytes(limit - 1);
        assert!(begin(&cache, 1).unwrap().append(&cache, &[1; 99], true, 0, 1).is_none());
        cache.set_max_bytes(limit);
        assert!(begin(&cache, 1).unwrap().append(&cache, &[1; 99], true, 0, 1).is_some());
        assert!(!cache.has_encoded());
    }

    #[test]
    fn private_file_damage_and_refused_scratch_cannot_replace_old_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let make = |byte| history(&cache, byte, &ReadFiles::default());
        make(1).write(&cache, 1);
        let path = cache.path(Kind::Encoded, 1);
        let old = std::fs::read(&path).unwrap();
        for mode in ["truncated", "altered", "appended", "allocation"] {
            let mut new = make(2);
            let f = &mut new.capture.file;
            match mode {
                "truncated" => f.set_len(9).unwrap(),
                "altered" => {
                    f.rewind().unwrap();
                    f.write_all(&[255]).unwrap();
                }
                "appended" => f.write_all(&[0]).unwrap(),
                _ => {}
            }
            NO_MEMORY_OVER.with(|limit| {
                let old = limit.replace(if mode == "allocation" { 0 } else { usize::MAX });
                new.write(&cache, 1);
                limit.set(old);
            });
            assert_eq!(std::fs::read(&path).unwrap(), old, "{mode}");
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
        assert!(begin(&cache, 1).is_some());
    }

    #[test]
    fn a_purge_drop_or_changed_source_prevents_late_publication() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
        let old = history(&cache, 1, &ReadFiles::default());
        let _ = cache.clear().delete(|_, _| true);
        assert!(!old.enqueue(&cache, 1));
        let path = dir.path().join("video");
        let name = path.to_str().unwrap();
        std::fs::write(&path, [1]).unwrap();
        let files = [ReadFile::new(name, FileStamp::native(name).unwrap())].into_iter().collect();
        let old = history(&cache, 2, &files);
        cache.drop_files([name]);
        cache.flush();
        assert!(!old.enqueue(&cache, 1));
        let old = history(&cache, 3, &files);
        std::fs::write(&path, [1, 2]).unwrap();
        old.write(&cache, 1);
        assert!(!cache.has_encoded());
        assert!(begin(&cache, 1).is_some());
    }
}
