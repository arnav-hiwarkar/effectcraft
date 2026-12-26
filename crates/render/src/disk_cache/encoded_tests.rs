use std::fs;

use super::*;
use crate::reads::{FileStamp, ReadFile};

fn unit(byte: u8) -> EncodedUnit {
    let mut unit = EncodedUnit::default();
    unit.packets.push(EncodedPacket { data: vec![byte; 128], key: true, offset: 0 });
    unit
}

fn store(dc: &DiskCache, key: u128, byte: u8, files: &ReadFiles) {
    assert!(dc.put_encoded(key, unit(byte), files, dc.drop_generation()));
    dc.flush();
    assert_eq!(dc.get_encoded(key), Some(unit(byte)));
}

fn source(path: &str) -> ReadFiles {
    [ReadFile::new(path, FileStamp::native(path).unwrap())].into_iter().collect()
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
    for fault in ["payload", "checksum", "truncated", "short header", "wrong kind", "wrong format", "missing"] {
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
            "missing" => fs::remove_file(&path).unwrap(),
            _ => unreachable!(),
        }
        if fault != "missing" {
            fs::write(&path, data).unwrap();
        }
        assert_eq!(dc.get_encoded(2), None, "{fault}");
        assert_eq!(fs::read(&good).unwrap(), original, "{fault}");
        assert_eq!(dc.get_encoded(1), Some(unit(1)), "{fault}");
    }
}
