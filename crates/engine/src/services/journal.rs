//! Opt-in redo log for native project saves and in-memory exports.
//! Only the caller supplies a destination. Never dispatch a path from disk.
use super::{FsServices, Services, config};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub(super) fn root() -> Option<PathBuf> {
    std::env::var_os("EFFECTCRAFT_PUBLISH_JOURNAL").filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl FsServices {
    /// Replay an interrupted native write to an explicitly authorized, resolved
    /// target. Set EFFECTCRAFT_PUBLISH_JOURNAL to an existing private directory
    /// outside the output tree. Returns false when disabled or nothing is pending.
    pub fn recover_write(&self, path: &str) -> io::Result<bool> {
        let Some(root) = root() else { return Ok(false) };
        publish(&root, path, None)
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

type Hash = [u8; 32];
const MISSING: Hash = [0; 32];

fn current(path: &str) -> io::Result<Hash> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(MISSING),
        Err(e) => Err(e),
        Ok(m) if m.is_file() => FsServices.file_fingerprint(path),
        Ok(_) => Err(io::Error::other("journal target must be a regular file")),
    }
}

fn seal(key: &Hash, before: &Hash, after: &Hash) -> Hash {
    Sha256::new().chain_update(key).chain_update(before).chain_update(after).finalize().into()
}

// An incomplete temporary file never acquires the ready name.
fn prepare(record: &Path, key: &Hash, before: &Hash, data: &[u8]) -> io::Result<()> {
    let dir = record.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let after: Hash = Sha256::digest(data).into();
    tmp.write_all(before)?;
    tmp.write_all(&after)?;
    tmp.write_all(&seal(key, before, &after))?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(record)?;
    sync_dir(dir)
}

fn entry(root: &Path, target: &Path) -> io::Result<(PathBuf, PathBuf, Hash)> {
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
    let absolute = dir.join(target.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let key = Sha256::digest(absolute.as_os_str().as_encoded_bytes());
    let record = root.join(format!("v1-{key:x}.redo"));
    if dir.starts_with(root.canonicalize()?) {
        return Err(io::Error::other("cannot publish into the journal directory"));
    }
    Ok((dir, record, key.into()))
}

pub(super) fn publish(root: &Path, path: &str, data: Option<&[u8]>) -> io::Result<bool> {
    let target = Path::new(path);
    let (dir, record, key) = entry(root, target)?;
    // Stable across record removal and process death. Never unlink the lock.
    let lock = File::options().create(true).truncate(false).read(true).write(true).open(root.join("publish.lock"))?;
    lock.lock()?;
    let finish = || -> io::Result<()> {
        sync_dir(&dir)?;
        fs::remove_file(&record)?;
        sync_dir(root)
    };
    if record.try_exists()? {
        let retry = data.map(|bytes| Hash::from(Sha256::digest(bytes)));
        let committed = replay(&record, &key, path, retry)?;
        finish()?;
        if retry.is_none_or(|hash| hash == committed) {
            return Ok(true);
        }
        // A prior rename succeeded but its cleanup was interrupted. Continue
        // with the new save only after that commit is durable.
    }
    let Some(bytes) = data else { return Ok(false) };
    let before = current(path)?;
    prepare(&record, &key, &before, bytes)?;
    install(path, before, |out| out.write_all(bytes))?;
    finish()?;
    Ok(true)
}

fn install(path: &str, before: Hash, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let target = Path::new(path);
    if before == MISSING {
        // A late arrival must win even in the final window before rename.
        let mut tmp = tempfile::NamedTempFile::new_in(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        write(tmp.as_file_mut())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(target)?;
        return Ok(());
    }
    // Reuse the project writer's permission and group preservation on replacement.
    config::atomic_write_with(target, &[], |out, _| {
        write(out)?;
        out.sync_all()?;
        if current(path)? != before {
            return Err(io::Error::other("destination changed since the interrupted write"));
        }
        Ok(())
    })
}

fn replay(record: &Path, key: &Hash, path: &str, retry: Option<Hash>) -> io::Result<Hash> {
    if !fs::symlink_metadata(record)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut file = File::open(record)?;
    let (mut before, mut after, mut checksum) = ([0; 32], [0; 32], [0; 32]);
    file.read_exact(&mut before)?;
    file.read_exact(&mut after)?;
    file.read_exact(&mut checksum)?;
    if checksum != seal(key, &before, &after) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid publish journal header"));
    }
    let found = current(path)?;
    if found == after {
        return Ok(after);
    }
    if found != before {
        return Err(io::Error::other("destination changed since the interrupted write"));
    }
    if retry.is_some_and(|hash| hash != after) {
        return Err(io::Error::other("another write awaits recovery"));
    }
    install(path, before, |out| {
        let mut digest = Sha256::new();
        let mut buf = [0; 16384];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        if Hash::from(digest.finalize()) != after {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "damaged publish journal payload"));
        }
        Ok(())
    })?;
    Ok(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interrupted(root: &Path, path: &str, bytes: &[u8]) -> PathBuf {
        let (_, record, key) = entry(root, Path::new(path)).unwrap();
        prepare(&record, &key, &current(path).unwrap(), bytes).unwrap();
        record
    }

    #[test]
    fn replay_replaces_a_project_once_and_preserves_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let path = dir.path().join("work.ecproj");
        let path = path.to_str().unwrap();
        fs::write(path, b"saved").unwrap();
        let data = vec![42; 40000];
        let record = interrupted(root, path, &data);
        assert_eq!(fs::read(path).unwrap(), b"saved");
        assert!(publish(root, path, None).unwrap());
        assert_eq!(fs::read(path).unwrap(), data);
        assert!(!record.exists());
        fs::write(path, b"edited").unwrap();
        assert!(!publish(root, path, None).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"edited");
    }

    #[test]
    fn retry_after_rename_only_clears_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.png");
        let path = path.to_str().unwrap();
        let record = interrupted(journal.path(), path, b"complete");
        fs::write(path, b"complete").unwrap();
        let original = same_file::Handle::from_path(path).unwrap();
        publish(journal.path(), path, Some(b"complete")).unwrap();
        assert_eq!(original, same_file::Handle::from_path(path).unwrap());
        assert!(!record.exists());

        interrupted(journal.path(), path, b"complete");
        publish(journal.path(), path, Some(b"new export")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new export");
        assert!(!record.exists());
    }

    #[test]
    fn a_record_copied_to_another_target_is_rejected_even_with_the_same_old_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let first = dir.path().join("first.png");
        let other = dir.path().join("other.png");
        let record = interrupted(root, first.to_str().unwrap(), b"first");
        let (_, wrong, _) = entry(root, &other).unwrap();
        fs::copy(&record, &wrong).unwrap();
        assert_eq!(publish(root, other.to_str().unwrap(), None).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!other.exists());
        assert!(publish(root, first.to_str().unwrap(), None).unwrap());
        assert_eq!(fs::read(first).unwrap(), b"first");
    }

    #[test]
    fn damaged_payload_never_reaches_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xml");
        let path = path.to_str().unwrap();
        fs::write(path, b"prior").unwrap();
        let record = interrupted(journal.path(), path, b"timeline");
        let len = record.metadata().unwrap().len();
        File::options().write(true).open(&record).unwrap().set_len(len - 1).unwrap();
        assert_eq!(publish(journal.path(), path, None).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(path).unwrap(), b"prior");
        assert!(record.exists());
    }

    #[test]
    fn concurrent_creation_during_staging_wins() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame.png");
        let result = install(target.to_str().unwrap(), MISSING, |out| {
            out.write_all(b"staged")?;
            fs::write(&target, b"other")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"other");
    }

    #[test]
    fn pending_export_blocks_unrelated_retry_and_protects_late_arrivals() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let path = dir.path().join("out.aep");
        let path = path.to_str().unwrap();
        let record = interrupted(root, path, b"export");
        assert!(publish(root, path, Some(b"different")).is_err());
        assert!(!Path::new(path).exists());
        fs::write(path, b"other").unwrap();
        assert!(publish(root, path, None).is_err());
        assert_eq!(fs::read(path).unwrap(), b"other");
        assert!(record.exists());
        fs::remove_file(path).unwrap();
        publish(root, path, Some(b"export")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"export");
        publish(root, path, Some(b"next")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"next");
        assert!(!record.exists());
    }
}
