//! A whole movie can be larger than the packet cache's in-memory read window.
//! Validate the sealed entry first. Keep the same handle and verify every record
//! against that pass before allowing it to reach a staged output.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::encoded_read::Checked;
use super::history::{MAX_FILE, MAX_LIST, MAX_PACKET, MAX_PACKETS};
use super::{DiskCache, EncodedPacket, EncodedUnit, EntryFiles, Kind, checksum_extend, encoded_read};

const RECORD: usize = 13;

struct Record {
    header: [u8; RECORD],
    // Sealed envelope checksum through the end of this packet.
    sum: u64,
}

struct Index {
    records: Vec<Record>,
    bytes: u64,
    before_first: u64,
}

// Purge and reload counters are local to one cache instance. Keep only
// the slot alive so reopening the same folder cannot alias an old proof.
#[derive(Clone, Debug)]
struct ReplayGeneration {
    slot: Arc<AtomicU64>,
    number: u64,
}

impl ReplayGeneration {
    fn current(&self) -> bool {
        // The low bit only tracks a concurrent capture lease.
        self.slot.load(Ordering::Acquire) & !1 == self.number
    }

    fn matches(&self, slot: &Arc<AtomicU64>, number: u64) -> bool {
        self.number == number && Arc::ptr_eq(&self.slot, slot)
    }
}

impl PartialEq for ReplayGeneration {
    fn eq(&self, other: &Self) -> bool {
        self.matches(&other.slot, other.number)
    }
}

impl Eq for ReplayGeneration {}

// A purge can leave the open handle readable even after the entry is gone.
// Stop on the next refill instead of indexing the rest of a revoked movie.
struct HistoryFile {
    file: File,
    generation: ReplayGeneration,
}

impl Read for HistoryFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.generation.current() {
            return Err(invalid());
        }
        self.file.read(buf)
    }
}

impl Seek for HistoryFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

struct Verified<T> {
    body: T,
    sources: Sources,
    file: BufReader<HistoryFile>,
}

/// Retained until publication. Recheck source stamps even after the last packet.
#[derive(PartialEq, Eq)]
pub struct Sources {
    files: EntryFiles,
    generation: ReplayGeneration,
    drops: (u64, Vec<Arc<str>>),
}

impl Sources {
    /// Match the dependency list of a freshly encoded group, even if
    /// another export has since replaced its entry under the same key.
    pub fn matches_files(&self, expected: &EntryFiles) -> bool {
        &self.files == expected
    }

    /// Budget the entries and paths retained by a replay. The caller
    /// separately bounds the number of snapshots and their fixed overhead.
    pub fn list_bytes(&self) -> usize {
        self.files.files().iter().map(|file| std::mem::size_of_val(file) + file.path.len()).sum()
    }

    /// Check every retained list at one cache invalidation boundary. A reload
    /// of an early source while a later list is being statted must still win.
    /// All filesystem calls happen before taking the queue lock.
    pub fn all_unchanged(snapshots: &[Self], cache: &DiskCache) -> bool {
        if snapshots.is_empty() {
            return true;
        }
        // Retained lists have already checked any drops pending at open.
        if snapshots.iter().any(|s| !s.drops.1.is_empty()) {
            return false;
        }
        // packet_sources required strictly increasing paths at admission.
        // Only multiple snapshots need a map to reconcile shared paths.
        let unchanged = match snapshots {
            [single] => single.files.unchanged(None),
            _ => EntryFiles::unchanged_together(snapshots.iter().map(|s| &s.files)),
        };
        unchanged && Self::still_current(snapshots, cache)
    }

    // Pending drops at open have already been checked. Sample reloads and
    // purges together after the last source probe, without repeating I/O.
    fn still_current(snapshots: &[Self], cache: &DiskCache) -> bool {
        let Ok(queue) = cache.queue.0.lock() else { return false };
        let generation = cache.history_slot.load(Ordering::Acquire) & !1;
        // Both the forgotten-path floor and every individual mark are at
        // most the current generation. Avoid hashing paths under the queue
        // lock when no reload has happened since this snapshot was taken.
        let drops = &queue.drops;
        queue.purges == 0
            && snapshots.iter().all(|s| {
                s.generation.matches(&cache.history_slot, generation)
                    && (s.drops.0 == drops.generation || !drops.stale(s.files.files().iter().map(|f| &f.path), s.drops.0))
            })
    }

    pub fn unchanged(&self, cache: &DiskCache) -> bool {
        // A drop pending at open may have completed without another bump.
        if !self.drops.1.is_empty() && cache.made_of_dropped(&self.files, &self.drops) {
            return false;
        }
        self.files.unchanged(None) && Self::still_current(std::slice::from_ref(self), cache)
    }
}

/// Verified one-packet-per-frame stream. There is no seek to a different
/// history. A late failure requires discarding the entire staged attempt.
pub struct HistoryReader {
    file: BufReader<HistoryFile>,
    length: u64,
    sum: u64,
    records: std::vec::IntoIter<Record>,
    packet: EncodedPacket,
    sources: Sources,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "cached video changed during replay")
}

#[test]
fn purge_stops_both_prefetched_packets_and_an_in_progress_index() {
    use super::history::Capture;
    use crate::reads::ReadFiles;

    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 25).unwrap();
    let packet = |len| EncodedPacket { data: vec![37; len], key: true, offset: 0, after: 1 };
    let unit = EncodedUnit { packets: vec![packet(10), packet(20), packet(128 << 10)] };
    assert!(cache.put_encoded(1, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
    cache.flush();
    let len = cache.encoded_bytes(1).unwrap();
    let mut cursor = cache.open_history(1, len, 3, None).unwrap();
    let capture = Capture::begin(&cache, cache.history_epoch(), 1, 0, |dir| tempfile::tempfile_in(dir), |_| Some(u64::MAX)).unwrap();
    assert_eq!(cursor.packet().unwrap(), &packet(10));
    drop(capture);
    let mut entered = false;
    let result = cache.read_history(1, len, 3, |reader, _| {
        entered = true;
        let _purged = cache.clear();
        assert!(cursor.packet().is_err());
        // The prefix may already be in memory. The remaining movie must
        // fail at the next file read, even with a valid open handle.
        assert!(io::copy(reader, &mut io::sink()).is_err());
        Some(())
    });
    assert!(entered && result.is_none());
    assert!(cursor.finish(&cache).is_err());
}

#[test]
fn a_single_history_still_checks_pending_reloads_and_edits_without_a_reload() {
    use crate::reads::{FileStamp, ReadFile};

    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let path = dir.path().join("overlay");
    let path = path.to_str().unwrap();
    std::fs::write(path, b"old").unwrap();
    let read = ReadFile::new(path, FileStamp::native(path).unwrap());
    let files = EntryFiles::of(&[read].into_iter().collect(), None).unwrap().settled(std::time::SystemTime::now()).unwrap();
    let mut sources = [Sources { files, generation: cache.replay_generation().unwrap(), drops: cache.drops_now() }];
    assert!(Sources::all_unchanged(&sources, &cache));
    // Simulate the opening snapshot of a sweep which has since finished.
    sources[0].drops.1.push(Arc::from(path));
    assert!(!sources[0].unchanged(&cache));
    assert!(!Sources::all_unchanged(&sources, &cache));
    sources[0].drops.1.clear();
    std::fs::write(path, b"edited").unwrap();
    assert!(!Sources::all_unchanged(&sources, &cache));
}

#[test]
fn a_reload_during_a_buffered_source_probe_revokes_admission_even_with_unchanged_bytes() {
    use crate::reads::{FileStamp, ReadFile};

    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let path = dir.path().join("source");
    let path = path.to_str().unwrap();
    std::fs::write(path, b"frame").unwrap();
    let read = ReadFile::new(path, FileStamp::native(path).unwrap());
    let files = EntryFiles::of(&[read].into_iter().collect(), None).unwrap().settled(std::time::SystemTime::now()).unwrap();
    let generation = cache.replay_generation().unwrap();
    let sources = [Sources { files, generation: generation.clone(), drops: cache.drops_now() }];
    cache.drop_files(["unrelated"]);
    assert!(Sources::still_current(&sources, &cache));
    assert!(Sources::all_unchanged(&sources, &cache));
    cache.drop_files([path]);
    assert!(sources[0].files.unchanged(None));
    assert_eq!(cache.replay_generation(), Some(generation));
    assert!(!Sources::still_current(&sources, &cache));
    assert!(!Sources::all_unchanged(&sources, &cache));
}

fn packet_len(header: &[u8; RECORD]) -> usize {
    u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize
}

#[test]
fn packet_checksums_end_at_logical_boundaries_even_inside_the_prefetched_list_buffer() {
    use super::super::{FORMAT_ENCODED_FILES, checksum, encode_unit, seal_format};

    let packet = |len| EncodedPacket { data: vec![51; len], key: true, offset: -1, after: 1 };
    let unit = EncodedUnit { packets: vec![packet(3), packet(29), packet(99_001), packet(11)] };
    let mut payload = Vec::new();
    EntryFiles::default().encode(&mut payload);
    payload.extend_from_slice(&7_u128.to_le_bytes());
    encode_unit(&mut payload, unit.clone());
    let sealed = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &payload);
    let count = unit.packets.len();
    let (index, _) = encoded_read::read_entry(&sealed[..], sealed.len(), 7, count, MAX_LIST, |reader, bytes| index(reader, bytes, count, None)).unwrap();
    let mut end = sealed.len() - 8 - index.bytes as usize + 4;
    assert_eq!(index.before_first, checksum(&sealed[..end]));
    for (record, packet) in index.records.iter().zip(&unit.packets) {
        end += RECORD + packet.data.len();
        assert_eq!(record.sum, checksum(&sealed[..end]));
    }
    assert_eq!(end, sealed.len() - 8);
}

fn index(reader: &mut Checked<'_>, bytes: usize, count: usize, stop: Option<&AtomicBool>) -> Option<Index> {
    let mut n = [0; 4];
    reader.read_exact(&mut n).ok()?;
    if count == 0 || count > MAX_PACKETS || u32::from_le_bytes(n) as usize != count {
        return None;
    }
    let before_first = reader.sum();
    let mut payload = bytes.checked_sub(4 + RECORD * count)?;
    if payload.checked_add(16 * count)? as u64 > MAX_FILE {
        return None;
    }
    let mut records = Vec::new();
    records.try_reserve_exact(count).ok()?;
    let mut chunk = super::zeroed(64 << 10, 0u8)?;
    for i in 0..count {
        let mut header = [0; RECORD];
        reader.read_exact(&mut header).ok()?;
        let mut left = packet_len(&header);
        if !(1..=MAX_PACKET).contains(&left) || header[4] > 1 || (i == 0 && header[4] != 1) {
            return None;
        }
        payload = payload.checked_sub(left)?;
        while left != 0 {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                return None;
            }
            let n = left.min(chunk.len());
            reader.read_exact(&mut chunk[..n]).ok()?;
            left -= n;
        }
        records.push(Record { header, sum: reader.sum() });
    }
    (payload == 0).then_some(Index { records, bytes: bytes as u64, before_first })
}

impl DiskCache {
    /// One-pass buffered read with evidence for the final publication check.
    /// Reopening the same key later could observe a replacement entry's files.
    pub fn get_encoded_with_sources(&self, key: u128, max_file: u64, packets: usize, max_payload: usize) -> Option<(EncodedUnit, Sources)> {
        let generation = self.replay_generation()?;
        let (unit, files, since) = self.read_encoded_with_limits(key, max_file, packets, max_payload)?;
        let sources = Sources { files, generation, drops: (since, Vec::new()) };
        Sources::still_current(std::slice::from_ref(&sources), self).then_some((unit, sources))
    }

    // Purging invalidates the whole history even when there are no sources.
    // Coordinate the snapshot with the same queue lock used by clear().
    fn replay_generation(&self) -> Option<ReplayGeneration> {
        let queue = self.queue.0.lock().ok()?;
        (queue.purges == 0).then(|| ReplayGeneration { slot: self.history_slot.clone(), number: self.history_slot.load(Ordering::Acquire) & !1 })
    }

    /// Return a cursor only after verifying the complete entry, its embedded
    /// key, dependencies and advertised length. A miss never deletes a file.
    pub fn open_history(&self, key: u128, expected: u64, count: usize, stop: Option<&AtomicBool>) -> Option<HistoryReader> {
        let verified = self.read_history(key, expected, count, |reader, bytes| index(reader, bytes, count, stop))?;
        let Verified { body: Index { records, bytes, before_first }, sources, mut file } = verified;
        // Body includes its count. The last eight file bytes are the checksum.
        file.seek(SeekFrom::Start(expected.checked_sub(8 + bytes)?.checked_add(4)?)).ok()?;
        let packet = EncodedPacket { data: Vec::new(), key: false, offset: 0, after: 0 };
        Some(HistoryReader { file, sum: before_first, length: expected, records: records.into_iter(), packet, sources })
    }

    /// Read a bounded group straight into the muxer's owned packet buffers.
    /// Nothing escapes until the same envelope as a streamed history verifies.
    pub fn read_group(&self, key: u128, expected: u64, count: usize, max_payload: usize, stop: Option<&AtomicBool>) -> Option<(EncodedUnit, Sources)> {
        let verified = self.read_history(key, expected, count, |reader, bytes| {
            let unit = encoded_read::packets(reader, bytes, Some((count, max_payload.min(MAX_PACKET))), stop)?;
            unit.packets.iter().all(|p| !p.data.is_empty()).then_some(unit)
        })?;
        Some((verified.body, verified.sources))
    }

    fn read_history<T>(&self, key: u128, expected: u64, count: usize, decode: impl FnOnce(&mut Checked<'_>, usize) -> Option<T>) -> Option<Verified<T>> {
        let open = || {
            let generation = self.replay_generation()?;
            let drops = self.drops_now();
            if expected > MAX_FILE || count == 0 || count > MAX_PACKETS || self.encoded_bytes(key)? != expected {
                return None;
            }
            let file = File::open(self.path(Kind::Encoded, key)).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() != expected {
                return None;
            }
            let mut file = BufReader::new(HistoryFile { file, generation: generation.clone() });
            let (body, files) = encoded_read::read_entry(&mut file, usize::try_from(expected).ok()?, key, count, MAX_LIST, decode)?;
            self.file_checks.fetch_add(files.len() as u64, Ordering::Relaxed);
            let mut sources = Sources { files, generation, drops };
            if !sources.files.packet_sources() || !sources.unchanged(self) {
                return None;
            }
            // Pending paths already passed against this immutable list.
            // Keep the generation for reloads during delivery.
            sources.drops.1 = Vec::new();
            Some(Verified { body, sources, file })
        };
        let reader = open();
        if reader.is_none() {
            self.misses.fetch_add(1, Ordering::Relaxed);
        } else {
            self.hit(Kind::Encoded, key);
        }
        reader
    }
}

impl Record {
    fn timing(&self) -> (bool, i32, u32) {
        let [_, _, _, _, key, a, b, c, d, e, f, g, h] = self.header;
        (key == 1, i32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, g, h]))
    }
}

impl HistoryReader {
    /// Size or compare dependencies before submitting packets. Only finish()
    /// returns the revalidated snapshot to retain through publication.
    pub fn source_snapshot(&self) -> &Sources {
        &self.sources
    }

    /// A direct splice cannot rely on length and modification time alone.
    /// Even a valid replacement entry may name a source changed after an
    /// earlier group in this export was drawn.
    pub fn settled_before(&self, started: std::time::SystemTime) -> bool {
        self.sources.files.settled_before(started)
    }

    /// Sync flag, composition offset and input count for each remaining packet.
    /// Preflight a splice without reading payloads again. Packet delivery checks
    /// that the header still matches the one indexed here.
    pub fn timings(&self) -> impl ExactSizeIterator<Item = (bool, i32, u32)> + '_ {
        self.records.as_slice().iter().map(Record::timing)
    }

    /// Consume exactly one verified packet. A borrowed result cannot outlive
    /// the reusable buffer or be kept across the next call.
    pub fn packet(&mut self) -> io::Result<&EncodedPacket> {
        // A small packet can be entirely prefetched by the previous read.
        if !self.file.get_ref().generation.current() {
            return Err(invalid());
        }
        let record = self.records.as_slice().first().ok_or_else(invalid)?;
        let mut header = [0; RECORD];
        self.file.read_exact(&mut header)?;
        if header != record.header {
            return Err(invalid());
        }
        let len = packet_len(&header);
        let packet = &mut self.packet;
        // Keep the initialized prefix. Only growth needs zeroing, and no
        // borrowed packet escapes until read_exact overwrites every byte.
        let growth = len.saturating_sub(packet.data.len());
        packet.data.try_reserve_exact(growth).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        packet.data.resize(len, 0);
        self.file.read_exact(&mut packet.data)?;
        // Advance only after this packet reproduces its indexed boundary.
        // At the last record this also reproduces the sealed footer.
        if checksum_extend(checksum_extend(self.sum, &header), &packet.data) != record.sum {
            return Err(invalid());
        }
        self.sum = record.sum;
        (packet.key, packet.offset, packet.after) = record.timing();
        let _ = self.records.next();
        Ok(packet)
    }

    /// Require every packet and a complete file before committing the replay.
    pub fn finish(mut self, cache: &DiskCache) -> io::Result<Sources> {
        let input = self.file.get_ref();
        if self.records.len() != 0 || !input.generation.current() || input.file.metadata()?.len() != self.length {
            return Err(invalid());
        }
        let mut footer = [0; 8];
        self.file.read_exact(&mut footer)?;
        // A reload during the last file read must also revoke delivery.
        if u64::from_le_bytes(footer) != self.sum || self.file.read(&mut [0])? != 0 || !self.sources.unchanged(cache) {
            return Err(invalid());
        }
        Ok(self.sources)
    }
}
