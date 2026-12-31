use std::fs;
use std::time::SystemTime;

use super::*;
use crate::reads::{FileStamp, ReadFile};

fn unit(byte: u8) -> EncodedUnit {
    let mut unit = EncodedUnit::default();
    unit.packets.push(EncodedPacket { data: vec![byte; 128], key: true, offset: 0, after: 1 });
    unit
}

fn store(dc: &DiskCache, key: u128, byte: u8, files: &ReadFiles) {
    assert!(dc.put_encoded(key, unit(byte), files, dc.drop_generation(), SystemTime::now()));
    dc.flush();
    assert_eq!(dc.get_encoded(key), Some(unit(byte)));
}

fn source(path: &str) -> ReadFiles {
    [ReadFile::new(path, FileStamp::native(path).unwrap())].into_iter().collect()
}

// Exercise both ends of the no-change-time fallback on Unix runners too.
#[cfg(not(target_arch = "wasm32"))]
fn content_source(path: &str) -> ReadFiles {
    let stamp = FileStamp::native(path).unwrap();
    let identity = entry_files::read_identity_with(path, stamp, |_| None);
    [ReadFile { path: path.into(), stamp, identity }].into_iter().collect()
}

// Whole-history replay can skip drawing and encoding an unchanged movie.
// One picture from a superseded read invalidates that entire history.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn replacement_before_settlement_cannot_sign_old_packets_with_the_new_source() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    let replacement = dir.path().join("replacement");
    for (name, data) in [(&file, b"old"), (&replacement, b"new")] {
        fs::write(name, data).unwrap();
        fs::File::options().write(true).open(name).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    }
    let original = source(path);
    let content = content_source(path);
    let metadata = fs::metadata(path).unwrap();
    fs::rename(replacement, &file).unwrap();
    let fresh = source(path);
    assert_eq!(original.get(path), fresh.get(path));
    // A cached read can predate the job. Neither the start time nor the
    // weak stamp distinguishes these versions at settlement.
    let started = SystemTime::now();
    assert!(EntryFiles::of(&content, None).unwrap().settled_with(started, |_| None).is_none());
    // The media pool can finish decoding an already opened file after
    // the replacement. Its evidence must come from that original input.
    let decoded = [ReadFile::from_open_file(path, &metadata, Some(b"old"))].into_iter().collect();
    assert!(!dc.put_encoded(1, unit(1), &decoded, dc.drop_generation(), started));
    assert!(!dc.put_encoded(1, unit(1), &original, dc.drop_generation(), started));
    let capture = history::Capture::begin(&dc, dc.history_epoch(), 1, 0, |dir| tempfile::tempfile_in(dir), |_| Some(u64::MAX)).unwrap();
    assert!(capture.append(&dc, &[1], true, 0, 1).unwrap().finish(&dc, &original, started).is_none());
    let mut mixed = fresh.clone();
    mixed.extend(&original);
    assert!(!dc.put_encoded(1, unit(1), &mixed, dc.drop_generation(), started));
    store(&dc, 1, 2, &fresh);
}

#[test]
fn weak_frame_dependencies_cannot_be_upgraded_by_reopening_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    fs::write(path, b"source").unwrap();
    dc.put_frame_now(1, 1, 1, &[1; 4], &source(path));
    let (_, cached) = dc.get_frame(1, None).unwrap();
    assert!(!dc.put_encoded(1, unit(1), &cached, dc.drop_generation(), SystemTime::now()));
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn restored_time_cannot_revive_packets_on_filesystems_without_change_times() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    let write = |bytes: &[u8]| {
        fs::write(path, bytes).unwrap();
        fs::File::options().write(true).open(path).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    };
    let mut bytes = vec![17; 32_769];
    write(&bytes);
    let weak = EntryFiles::of(&content_source(path), None).unwrap();
    let sealed = weak.clone().settled_with(SystemTime::now(), |_| None).unwrap();
    assert!(!sealed.settled_before(SystemTime::now()));
    for (key, files) in [(1, weak.clone()), (2, sealed)] {
        Payload::Encoded(unit(7), files).write(&dc, Kind::Encoded, key, FORMAT_ENCODED_FILES);
    }
    let miss = |key| {
        let len = dc.encoded_bytes(key).unwrap();
        assert!(!dc.holds_encoded(key));
        assert!(dc.get_encoded_with_sources(key, len, 1, 1024).is_none());
        assert!(dc.read_group(key, len, 1, 1024, None).is_none());
        assert!(dc.open_history(key, len, 1, None).is_none());
        assert!(dc.get_encoded(key).is_none());
    };
    miss(1);
    let len = dc.encoded_bytes(2).unwrap();
    let (packet, proof) = dc.get_encoded_with_sources(2, len, 1, 1024).unwrap();
    assert_eq!(packet, unit(7));
    let mut cursor = dc.open_history(2, len, 1, None).unwrap();
    cursor.packet().unwrap();
    bytes[16_401] ^= 1;
    write(&bytes);
    assert!(weak.unchanged(None));
    assert!(!proof.unchanged(&dc));
    assert!(cursor.finish(&dc).is_err());
    miss(2);
}

#[test]
fn a_fresh_segment_replaces_a_stale_one_without_a_prior_get() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let dc = DiskCache::open(&cache, 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    fs::write(path, b"old").unwrap();
    let old = source(path);
    store(&dc, 1, 1, &old);
    store(&dc, 2, 2, &old);

    fs::write(path, b"changed").unwrap();
    assert_eq!(dc.get_encoded(1), None, "changed stamp");
    // Planning can skip a stale unit without issuing a full read for key 2.
    store(&dc, 2, 3, &source(path));
    drop(dc);
    let dc = DiskCache::open(cache, 1 << 20).unwrap();
    assert_eq!(dc.get_encoded(2), Some(unit(3)));
    assert_eq!(dc.get_encoded(1), None);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn buffered_proofs_follow_the_opened_sources_through_replacement_reload_and_purge() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    fs::write(path, b"old").unwrap();
    store(&dc, 1, 1, &source(path));
    let read = || dc.get_encoded_with_sources(1, dc.encoded_bytes(1).unwrap(), 1, 1024).unwrap();
    let (old, proof) = read();
    assert_eq!(old, unit(1));
    assert!(proof.unchanged(&dc));
    fs::write(path, b"longer").unwrap();
    store(&dc, 1, 2, &source(path));
    let (_, current) = read();
    assert!(!proof.unchanged(&dc));
    dc.drop_files(["unrelated"]);
    assert!(current.unchanged(&dc));
    dc.drop_files([path]);
    assert!(!current.unchanged(&dc));
    dc.flush();
    store(&dc, 1, 3, &ReadFiles::default());
    let (_, empty) = read();
    assert!(empty.unchanged(&dc));
    let _ = dc.clear();
    assert!(!empty.unchanged(&dc));
}

#[test]
fn a_valid_segment_under_another_key_is_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    store(&dc, 2, 2, &ReadFiles::default());
    fs::copy(dc.path(Kind::Encoded, 1), dc.path(Kind::Encoded, 2)).unwrap();
    assert_eq!(dc.get_encoded(2), None);
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
}

#[test]
fn damaged_segments_miss_and_leave_the_good_segment_intact() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    let good = dc.path(Kind::Encoded, 1);
    let original = fs::read(&good).unwrap();
    for fault in ["payload", "checksum", "truncated", "short header", "wrong kind", "wrong format", "short packet", "trailing byte", "missing"] {
        store(&dc, 2, 2, &ReadFiles::default());
        let path = dc.path(Kind::Encoded, 2);
        let mut data = fs::read(&path).unwrap();
        let end = data.len() - 8;
        match fault {
            "payload" => data[end - 1] ^= 1,
            "checksum" => data[end] ^= 1,
            "truncated" => data.truncate(end - 1),
            "short header" => data.truncate(5),
            // Seal these again so only the kind or format check can catch the mix-up.
            "wrong kind" => data = seal_format(Kind::Layer, FORMAT_ENCODED_FILES, &data[8..end]),
            "wrong format" => data = seal_format(Kind::Encoded, FORMAT_LAYER_FILES, &data[8..end]),
            // A valid envelope must still contain exactly one complete piece.
            "short packet" => data = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &data[8..end - 1]),
            "trailing byte" => data = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &data[8..=end]),
            "missing" => fs::remove_file(&path).unwrap(),
            _ => panic!("unknown fault in test fixture"),
        }
        if fault != "missing" {
            fs::write(&path, data).unwrap();
        }
        assert_eq!(dc.get_encoded(2), None, "{fault}");
        assert_eq!(fs::read(&good).unwrap(), original, "{fault}");
        assert_eq!(dc.get_encoded(1), Some(unit(1)), "{fault}");
    }
}

#[test]
fn a_temporary_source_outage_does_not_delete_a_good_segment() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    // (its folder goes away: moving the file itself changes when it was last changed)
    let disk = dir.path().join("disk");
    let away = dir.path().join("offline");
    fs::create_dir(&disk).unwrap();
    let path = disk.join("source");
    fs::write(&path, b"source").unwrap();
    store(&dc, 1, 1, &source(path.to_str().unwrap()));
    fs::rename(&disk, &away).unwrap();
    assert_eq!(dc.get_encoded(1), None);
    fs::rename(away, disk).unwrap();
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
}

#[test]
fn a_late_write_with_old_stamps_cannot_displace_a_fresh_segment() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    fs::write(path, b"old").unwrap();
    let before = source(path);
    fs::write(path, b"changed").unwrap();
    store(&dc, 1, 2, &source(path));
    dc.put_encoded(1, unit(1), &before, dc.drop_generation(), SystemTime::now());
    dc.flush();
    assert_eq!(dc.get_encoded(1), Some(unit(2)));
}

fn next_temp(dc: &DiskCache, key: u128) -> PathBuf {
    let n = dc.tmp_counter.load(Ordering::Relaxed);
    dc.path(Kind::Encoded, key).with_file_name(format!("{key:032x}.tmp.{}.{n}", std::process::id()))
}

#[test]
fn failed_publication_preserves_the_only_segment_at_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    store(&dc, 1, 1, &files);
    let path = dc.path(Kind::Encoded, 1);
    let original = fs::read(&path).unwrap();
    dc.set_max_bytes(dc.stats().bytes);
    // Fail both a new insertion and a replacement after staging but before rename.
    for key in [2, 1] {
        let tmp = next_temp(&dc, key);
        *dc.hook.lock().unwrap() = Some(Arc::new(move |at| {
            if at == At::WriteBeforePublish {
                let _ = fs::remove_file(&tmp);
            }
        }));
        let before = dc.stats();
        assert!(dc.put_encoded(key, unit(3), &files, dc.drop_generation(), SystemTime::now()));
        dc.flush();
        assert!(dc.stats().failed > before.failed);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(dc.get_encoded(1), Some(unit(1)));
        assert_eq!(dc.get_encoded(2), None);
    }
    *dc.hook.lock().unwrap() = None;
    store(&dc, 2, 2, &files);
    assert!(dc.stats().bytes <= dc.limit_bytes());
    assert_eq!(dc.get_encoded(1), None);
}

#[test]
fn an_occupied_temporary_name_cannot_truncate_a_prior_output() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 20).unwrap();
    let output = dir.path().join("prior.mov");
    fs::write(&output, b"completed movie").unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    let tmp = next_temp(&dc, 2);
    fs::hard_link(&output, &tmp).unwrap();
    assert!(dc.put_encoded(2, unit(2), &ReadFiles::default(), dc.drop_generation(), SystemTime::now()));
    dc.flush();
    assert_eq!(fs::read(output).unwrap(), b"completed movie");
    assert_eq!(fs::read(tmp).unwrap(), b"completed movie");
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
}

#[test]
fn a_failed_decode_cannot_unlink_a_concurrent_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    // Publish while the reader still holds the old bytes, then fail decoding them.
    let result = dc.get_checked(Kind::Encoded, 1, FORMAT_ENCODED_FILES, None, |_| {
        store(&dc, 1, 2, &ReadFiles::default());
        None::<EncodedUnit>
    });
    assert!(result.is_none());
    assert_eq!(dc.get_encoded(1), Some(unit(2)));
}

#[test]
fn a_segment_needs_staging_space_above_the_disk_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    dc.set_max_bytes(dc.stats().bytes);
    let total = 100 << 30;
    dc.set_disk_space(Some((total, disk_reserve(total))));
    // The replacement fits the quota, but even a temporary copy would breach the reserve.
    dc.put_encoded(1, unit(2), &ReadFiles::default(), dc.drop_generation(), SystemTime::now());
    dc.flush();
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
    dc.set_disk_space(None);
    store(&dc, 1, 2, &ReadFiles::default());
}

#[test]
fn refused_replacements_leave_a_good_piece_readable() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    store(&dc, 1, 1, &ReadFiles::default());
    let since = dc.drop_generation();
    let mut partial = ReadFiles::default();
    partial.mark_partial();
    assert!(!dc.put_encoded(1, unit(2), &partial, since, SystemTime::now()));
    assert!(!dc.put_encoded(1, EncodedUnit::default(), &ReadFiles::default(), since, SystemTime::now()));
    let file = dir.path().join("source");
    let path = file.to_str().unwrap();
    fs::write(path, b"old").unwrap();
    let mut stale = source(path);
    stale.note_since(since);
    dc.drop_files([path]);
    dc.flush();
    assert!(!dc.put_encoded(1, unit(2), &stale, dc.drop_generation(), SystemTime::now()));
    dc.flush();
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
}

#[test]
fn a_read_reservation_cannot_expand_when_an_encoded_piece_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    store(&dc, 1, 1, &files);
    let booked = dc.encoded_bytes(1).unwrap();
    let mut larger = unit(2);
    larger.packets.push(EncodedPacket { data: vec![3; 128], key: false, offset: -1, after: 2 });
    assert!(dc.put_encoded(1, larger.clone(), &files, dc.drop_generation(), SystemTime::now()));
    dc.flush();
    let actual = dc.encoded_bytes(1).unwrap();
    assert!(actual > booked);
    assert!(dc.get_encoded_with_limits(1, booked, 2, larger.len()).is_none());
    assert!(dc.get_encoded_with_limits(1, actual, 1, larger.len()).is_none());
    assert!(dc.get_encoded_with_limits(1, actual, 2, larger.len() - 1).is_none());
    // A failed read never unlinks a later publication.
    assert_eq!(dc.get_encoded_with_limits(1, actual, 2, larger.len()), Some(larger));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn complete_history_validates_before_replay_and_rejects_a_late_packet_change() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 25).unwrap();
    let original = EncodedUnit {
        packets: vec![
            EncodedPacket { data: vec![11; 70000], key: true, offset: -123, after: 2 },
            EncodedPacket { data: vec![22; 11000], key: false, offset: 123, after: u32::MAX },
        ],
    };
    assert!(dc.put_encoded(1, original.clone(), &ReadFiles::default(), dc.drop_generation(), SystemTime::now()));
    dc.flush();
    let length = dc.encoded_bytes(1).unwrap();
    let open = || dc.open_history(1, length, 2, None).unwrap();
    let buffered = |cap, stop| dc.read_group(1, length, 2, cap, stop);
    let stopped = AtomicBool::new(true);
    assert!(buffered(original.len(), Some(&stopped)).is_none());
    stopped.store(false, Ordering::Relaxed);
    assert!(buffered(original.len() - 1, None).is_none());
    let (owned, sources) = buffered(original.len(), Some(&stopped)).unwrap();
    assert_eq!(owned, original);
    assert!(sources.unchanged(&dc));
    assert!(dc.open_history(1, length, 3, None).is_none());
    assert!(dc.open_history(1, length - 1, 2, None).is_none());
    assert!(dc.open_history(1, length, 2, Some(&AtomicBool::new(true))).is_none());
    let mut partial = open();
    assert_eq!(partial.packet().unwrap(), &original.packets[0]);
    assert!(partial.finish(&dc).is_err());
    let mut valid = open();
    for expected in &original.packets {
        assert_eq!(valid.packet().unwrap(), expected);
    }
    assert!(valid.finish(&dc).unwrap().unchanged(&dc));

    // Corrupt the last byte of the second payload after validating the first pass.
    let mut reader = open();
    let path = dc.path(Kind::Encoded, 1);
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::End(-9)).unwrap();
    file.write_all(&[99]).unwrap();
    drop(file);
    assert_eq!(reader.packet().unwrap(), &original.packets[0]);
    assert!(reader.packet().is_err());
    assert!(reader.finish(&dc).is_err());
    assert!(dc.open_history(1, length, 2, None).is_none());
    assert!(buffered(original.len(), None).is_none());
    assert_eq!(owned, original);
    assert!(path.exists());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn history_rejects_a_short_read_even_when_the_previous_packet_supplies_the_missing_tail() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 25).unwrap();
    let original = EncodedUnit {
        packets: vec![
            EncodedPacket { data: vec![1; 32000], key: true, offset: 0, after: 1 },
            EncodedPacket { data: vec![2; 17], key: false, offset: -3, after: 2 },
            EncodedPacket { data: vec![3; 96000], key: false, offset: 3, after: 3 },
            EncodedPacket { data: vec![3; 96000], key: false, offset: 0, after: u32::MAX },
        ],
    };
    assert!(dc.put_encoded(1, original.clone(), &ReadFiles::default(), dc.drop_generation(), SystemTime::now()));
    dc.flush();
    let bytes = dc.encoded_bytes(1).unwrap();
    let mut reader = dc.open_history(1, bytes, original.packets.len(), None).unwrap();
    for expected in &original.packets[..3] {
        assert_eq!(reader.packet().unwrap(), expected);
    }
    // Drop the footer and part of the identical final payload. A partial
    // read into the previous packet could otherwise pass the checksum.
    let file = fs::OpenOptions::new().write(true).open(dc.path(Kind::Encoded, 1)).unwrap();
    file.set_len(bytes - 8 - 32000).unwrap();
    assert!(reader.packet().is_err());
    assert!(reader.finish(&dc).is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn replayed_movie_depends_on_sources_through_publication() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 25).unwrap();
    let path = dir.path().join("source");
    fs::write(&path, b"first").unwrap();
    store(&dc, 1, 17, &source(path.to_str().unwrap()));
    let mut reader = dc.open_history(1, dc.encoded_bytes(1).unwrap(), 1, None).unwrap();
    assert_eq!(reader.packet().unwrap(), &unit(17).packets[0]);
    let sources = reader.finish(&dc).unwrap();
    assert!(sources.unchanged(&dc));
    fs::write(&path, b"second version").unwrap();
    assert!(!sources.unchanged(&dc));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn purge_revokes_an_already_verified_history_without_source_files() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path().join("cache"), 1 << 25).unwrap();
    store(&dc, 1, 41, &ReadFiles::default());
    let mut reader = dc.open_history(1, dc.encoded_bytes(1).unwrap(), 1, None).unwrap();
    assert_eq!(reader.packet().unwrap(), &unit(41).packets[0]);
    let sources = reader.finish(&dc).unwrap();
    assert!(sources.unchanged(&dc));
    let _purged = dc.clear();
    assert!(!sources.unchanged(&dc));
}

#[test]
fn shrinking_the_limit_during_staging_does_not_resurrect_an_evicted_segment() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    store(&dc, 1, 1, &files);
    let cache = Arc::downgrade(&dc);
    *dc.hook.lock().unwrap() = Some(Arc::new(move |at| {
        if at == At::WriteBeforePublish {
            cache.upgrade().unwrap().set_max_bytes(0);
        }
    }));
    assert!(dc.put_encoded(1, unit(2), &files, dc.drop_generation(), SystemTime::now()));
    dc.flush();
    assert!(!dc.has_encoded());
    assert_eq!(dc.encoded_bytes(1), None);
    assert_eq!(dc.stats().bytes, 0);
    assert!(!dc.path(Kind::Encoded, 1).exists());
}

#[test]
fn late_eviction_preserves_a_republished_segment_and_its_single_charge() {
    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    store(&dc, 1, 1, &files);
    let victims = dc.index.lock().unwrap().evict(0);
    assert!(!dc.has_encoded());
    store(&dc, 1, 2, &files);
    dc.unlink_victims(victims);
    assert_eq!(dc.get_encoded(1), Some(unit(2)));
    assert_eq!(dc.stats().bytes, fs::metadata(dc.path(Kind::Encoded, 1)).unwrap().len());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn memory_pressure_releases_only_the_queued_replacement() {
    use crate::memory::MemoryHolder;

    let dir = tempfile::tempdir().unwrap();
    let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
    let files = ReadFiles::default();
    store(&dc, 1, 1, &files);
    let booked = dc.encoded_bytes(1).unwrap();
    let cache = Arc::downgrade(&dc);
    let (send, received) = std::sync::mpsc::channel();
    // The writer is busy with key 2, so the replacement cannot race the accountant.
    *dc.hook.lock().unwrap() = Some(Arc::new(move |at| {
        if at == At::WriteBeforePublish {
            let dc = cache.upgrade().unwrap();
            let replacement = unit(3);
            let queued = dc.put_encoded(1, replacement, &ReadFiles::default(), dc.drop_generation(), SystemTime::now());
            let before = dc.bytes();
            let released = dc.drop_oldest();
            let _ = send.send((queued, before, released, dc.bytes(), dc.drop_oldest()));
        }
    }));
    store(&dc, 2, 2, &files);
    let bytes = unit(3).len();
    assert_eq!(received.try_recv().unwrap(), (true, bytes, bytes, 0, 0));
    assert_eq!(dc.get_encoded(1), Some(unit(1)));
    assert_eq!(dc.stats().bytes, booked + dc.encoded_bytes(2).unwrap());
}
