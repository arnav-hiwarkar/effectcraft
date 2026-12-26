//! Trusted private cache directory. A single writer owns the directory for
//! the job. Contending exports bypass the cache rather than waiting.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use effectcraft_render::disk_cache::{DiskIndex, Kind, entry_name, parse_entry_name};
use sha2::{Digest, Sha256};

use super::key::Key;

const HEADER: u64 = 40; // little-endian payload length followed by SHA-256(key || length || payload)
const MAX_SAMPLE: u64 = 32 << 20;
// Charging a minimum per entry bounds the index and file count as well.
const MIN_CHARGE: u64 = 64 << 10;

pub(super) struct Store {
    root: PathBuf,
    _lock: File,
    index: Mutex<DiskIndex>,
    budget: u64,
}

// The renderer's 128-bit index only locates candidates. A name collision
// cannot hit: validation always uses the full 256-bit action key.
fn slot(key: Key) -> u128 {
    let mut name = [0; 16];
    name.copy_from_slice(&key[..16]);
    u128::from_be_bytes(name)
}

fn checksum(key: Key, data: &[u8]) -> Key {
    Sha256::new().chain_update(key).chain_update((data.len() as u64).to_le_bytes()).chain_update(data).finalize().into()
}

impl Store {
    pub fn open(root: &Path, budget: u64) -> io::Result<Self> {
        let root = root.join("effectcraft-prores-v1");
        fs::DirBuilder::new().mode(0o700).recursive(true).create(&root)?;
        // A checksum detects damage but does not authenticate another
        // writer. Refuse a shared, foreign or symlinked cache directory.
        let meta = fs::symlink_metadata(&root)?;
        if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != fs::metadata("/proc/self")?.uid() {
            return Err(io::Error::other("expected a private segment cache directory"));
        }
        let lock = File::open(&root)?;
        lock.try_lock().map_err(io::Error::other)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            if entry.file_name() == "sample.tmp" {
                // Interrupted before rename. No other writer under the lock.
                fs::remove_file(entry.path())?;
                continue;
            }
            let Some(id) = entry.file_name().to_str().and_then(parse_entry_name) else { continue };
            if entry.file_name() != std::ffi::OsStr::new(&entry_name(id)) {
                continue;
            }
            let meta = entry.metadata()?;
            entries.push((meta.modified()?, id, meta.len().max(MIN_CHARGE)));
        }
        entries.sort_unstable();
        let mut index = DiskIndex::default();
        for (_, id, size) in entries {
            index.insert(Kind::Frame, id, size);
        }
        let store = Self { root, _lock: lock, index: Mutex::new(index), budget };
        store.reserve(&mut store.index.lock().unwrap_or_else(std::sync::PoisonError::into_inner), 0)?;
        Ok(store)
    }

    fn reserve(&self, index: &mut DiskIndex, bytes: u64) -> io::Result<()> {
        if index.total() <= self.budget - bytes {
            return Ok(());
        }
        for (kind, id) in index.lru_order() {
            fs::remove_file(self.root.join(entry_name(id)))?;
            index.remove(kind, id);
            if index.total() <= self.budget - bytes {
                break;
            }
        }
        Ok(())
    }

    pub fn get(&self, key: Key) -> Option<Vec<u8>> {
        let id = slot(key);
        let mut index = self.index.lock().ok()?;
        if !index.touch(Kind::Frame, id) {
            return None;
        }
        let mut file = File::open(self.root.join(entry_name(id))).ok()?;
        drop(index); // open descriptor pins the original file across a rename
        let size = file.metadata().ok()?.len().checked_sub(HEADER)?;
        if !(1..=MAX_SAMPLE).contains(&size) {
            return None;
        }
        let mut len = [0; 8];
        let mut digest = [0; 32];
        file.read_exact(&mut len).ok()?;
        if u64::from_le_bytes(len) != size {
            return None;
        }
        file.read_exact(&mut digest).ok()?;
        let mut data = vec![0; size as usize];
        file.read_exact(&mut data).ok()?;
        (checksum(key, &data) == digest).then_some(data)
    }

    pub fn invalidate(&self, key: Key) {
        let id = slot(key);
        if let Ok(mut index) = self.index.lock()
            && fs::remove_file(self.root.join(entry_name(id))).is_ok()
        {
            index.remove(Kind::Frame, id);
        }
    }

    pub fn put(&self, key: Key, data: &[u8]) -> io::Result<()> {
        let size = data.len() as u64;
        let charge = (HEADER + size).max(MIN_CHARGE);
        if !(1..=MAX_SAMPLE).contains(&size) || charge > self.budget {
            return Ok(());
        }
        let digest = checksum(key, data);
        let id = slot(key);
        let mut index = self.index.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.reserve(&mut index, charge)?;
        let path = self.root.join("sample.tmp");
        let mut file = File::create_new(&path)?;
        let write = || -> io::Result<()> {
            file.write_all(&size.to_le_bytes())?;
            file.write_all(&digest)?;
            file.write_all(data)?;
            drop(file);
            fs::rename(&path, self.root.join(entry_name(id)))
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(path);
            return Err(e);
        }
        index.insert(Kind::Frame, id, charge);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contention_and_redirected_cache_directories_bypass_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let _owner = Store::open(dir.path(), MIN_CHARGE).unwrap();
        assert!(Store::open(dir.path(), MIN_CHARGE).is_err());
        let redirected = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path(), redirected.path().join("effectcraft-prores-v1")).unwrap();
        assert!(Store::open(redirected.path(), MIN_CHARGE).is_err());
    }

    #[test]
    fn survives_reopen_and_rejects_short_corrupt_or_misplaced_samples() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(dir.path(), 2 * MIN_CHARGE).unwrap();
        let key = [1; 32];
        let cache = open();
        assert!(cache.get(key).is_none());
        cache.put(key, b"original").unwrap();
        drop(cache);
        let cache = open();
        assert_eq!(cache.get(key).unwrap(), b"original");
        let mut other = key;
        other[31] ^= 1;
        assert!(cache.get(other).is_none());
        let file = cache.root.join(entry_name(slot(key)));
        let original = fs::read(&file).unwrap();
        for end in [0, 7, original.len() - 1] {
            fs::write(&file, &original[..end]).unwrap();
            assert!(cache.get(key).is_none());
        }
        for byte in [0, 9, original.len() - 1] {
            let mut bad = original.clone();
            bad[byte] ^= 1;
            fs::write(&file, bad).unwrap();
            assert!(cache.get(key).is_none());
        }
        cache.put(key, b"repaired").unwrap();
        assert_eq!(cache.get(key).unwrap(), b"repaired");
    }

    #[test]
    fn evicts_cold_files_and_declines_oversized_packets() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::open(dir.path(), 2 * MIN_CHARGE).unwrap();
        cache.put([1; 32], b"one").unwrap();
        cache.put([2; 32], b"two").unwrap();
        assert!(cache.get([1; 32]).is_some());
        cache.put([3; 32], b"three").unwrap();
        cache.put([4; 32], &vec![0; 2 * MIN_CHARGE as usize]).unwrap();
        drop(cache);
        let cache = Store::open(dir.path(), 2 * MIN_CHARGE).unwrap();
        assert!(cache.get([1; 32]).is_some());
        assert!(cache.get([2; 32]).is_none());
        assert!(cache.get([3; 32]).is_some());
        assert!(cache.get([4; 32]).is_none());
    }
}
