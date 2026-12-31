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

fn current(path: &Path) -> io::Result<Hash> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(MISSING),
        Err(e) => Err(e),
        Ok(m) if m.is_file() => FsServices.file_fingerprint(path.to_str().ok_or(io::ErrorKind::InvalidInput)?),
        Ok(_) => Err(io::Error::other("journal target must be a regular file")),
    }
}

/// Follow a final-component symlink chain (including a dangling link) so a
/// write goes through the link to its real target and both names journal
/// under one record. Relative links resolve against their parent.
fn resolve(target: &Path) -> io::Result<PathBuf> {
    let mut path = if target.is_absolute() { target.to_path_buf() } else { std::env::current_dir()?.join(target) };
    for _ in 0..40 {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => {
                let link = fs::read_link(&path)?;
                path = if link.is_absolute() { link } else { path.parent().unwrap_or(Path::new("/")).join(link) };
            }
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many symbolic links in journal target"))
}

fn seal(key: &Hash, before: &Hash, after: &Hash) -> Hash {
    Sha256::new().chain_update(key).chain_update(before).chain_update(after).finalize().into()
}

// An incomplete temporary file never acquires the ready name. With `replace`,
// the synced replacement atomically takes the pending record's name, so a
// crash mid-supersede keeps either the old or the new recoverable save.
fn prepare(record: &Path, key: &Hash, before: &Hash, data: &[u8], replace: bool) -> io::Result<()> {
    let dir = record.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let after: Hash = Sha256::digest(data).into();
    tmp.write_all(before)?;
    tmp.write_all(&after)?;
    tmp.write_all(&seal(key, before, &after))?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(record).map_err(|e| e.error)?;
    } else {
        tmp.persist_noclobber(record)?;
    }
    sync_dir(dir)
}

fn entry(root: &Path, target: &Path) -> io::Result<(PathBuf, PathBuf, PathBuf, Hash)> {
    let target = resolve(target)?;
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
    // Absolute from here on: a bare filename has no parent for staging.
    let absolute = dir.join(target.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let key = Sha256::digest(absolute.as_os_str().as_encoded_bytes());
    let record = root.join(format!("v1-{key:x}.redo"));
    if dir.starts_with(root.canonicalize()?) {
        return Err(io::Error::other("cannot publish into the journal directory"));
    }
    Ok((dir, absolute, record, key.into()))
}

pub(super) fn publish(root: &Path, path: &str, data: Option<&[u8]>) -> io::Result<bool> {
    let (dir, target, record, key) = entry(root, Path::new(path))?;
    let path = target.as_path();
    if data.is_none() && !record.try_exists()? {
        return Ok(false);
    }
    // Stable across record removal and process death. Never unlink the lock.
    let lock = File::options().create(true).truncate(false).read(true).write(true).open(root.join("publish.lock"))?;
    lock.lock()?;
    let finish = || -> io::Result<()> {
        sync_dir(&dir)?;
        fs::remove_file(&record)?;
        sync_dir(root)
    };
    let pending = record.try_exists()?;
    let Some(bytes) = data else {
        if pending {
            replay(&record, &key, path)?;
            finish()?;
        }
        return Ok(pending);
    };
    let before = current(path)?;
    if pending {
        // Explicit saves supersede even unreadable records. Only consult the
        // header to avoid replacing a file already installed by this save.
        let installed = header(&record, &key).is_ok_and(|(_, _, after)| after == before && after == Hash::from(Sha256::digest(bytes)));
        if installed {
            finish()?;
            return Ok(true);
        }
    }
    prepare(&record, &key, &before, bytes, pending)?;
    install(path, before, |out| out.write_all(bytes))?;
    finish()?;
    Ok(true)
}

fn install(path: &Path, before: Hash, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    if before == MISSING {
        // A late arrival must win even in the final window before rename.
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        write(tmp.as_file_mut())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path)?;
        return Ok(());
    }
    // Reuse the project writer's permission and group preservation on replacement.
    config::atomic_write_with(path, &[], |out, _| {
        write(out)?;
        out.sync_all()?;
        if current(path)? != before {
            return Err(io::Error::other("destination changed since the interrupted write"));
        }
        Ok(())
    })
}

fn header(record: &Path, key: &Hash) -> io::Result<(File, Hash, Hash)> {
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
    Ok((file, before, after))
}

fn replay(record: &Path, key: &Hash, path: &Path) -> io::Result<()> {
    let (mut file, before, after) = header(record, key)?;
    let found = current(path)?;
    if found == after {
        return Ok(());
    }
    if found != before {
        return Err(io::Error::other("destination changed since the interrupted write"));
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interrupted(root: &Path, path: &str, bytes: &[u8]) -> PathBuf {
        let (_, _, record, key) = entry(root, Path::new(path)).unwrap();
        prepare(&record, &key, &current(Path::new(path)).unwrap(), bytes, false).unwrap();
        record
    }

    #[test]
    fn read_recovers_only_the_requested_file_and_tolerates_conflicts() {
        // Isolate the opt-in environment variable from parallel tests.
        if let Some(dir) = std::env::var_os("EFFECTCRAFT_TEST_READ_DIR") {
            let dir = PathBuf::from(dir);
            let path = dir.join("project");
            let path = path.to_str().unwrap();
            let root = root().unwrap();
            let record = interrupted(&root, path, b"saved");
            let other = dir.join("other");
            let pending = interrupted(&root, other.to_str().unwrap(), b"unrelated");
            assert_eq!(FsServices.read_file(path).unwrap(), b"saved");
            assert!(!record.exists());
            assert!(pending.exists() && !other.exists());

            interrupted(&root, path, b"next");
            fs::write(path, b"edited").unwrap();
            assert_eq!(FsServices.read_file(path).unwrap(), b"edited");
            assert!(record.exists());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("read_recovers_only_the_requested_file_and_tolerates_conflicts")
            .env("EFFECTCRAFT_TEST_READ_DIR", dir.path())
            .env("EFFECTCRAFT_PUBLISH_JOURNAL", journal.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn bare_filename_resolves_to_an_absolute_install_path() {
        let journal = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(".").unwrap();
        let name = Path::new(file.path().file_name().unwrap());
        let (_, target, _, _) = entry(journal.path(), name).unwrap();
        assert_eq!(target, Path::new(".").canonicalize().unwrap().join(name));
        file.close().unwrap();
        publish(journal.path(), target.to_str().unwrap(), Some(b"frame")).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"frame");
        fs::remove_file(target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn relative_symlink_chain_shares_the_real_targets_record() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        let middle = dir.path().join("middle");
        symlink("real", &middle).unwrap();
        symlink("middle", &link).unwrap();
        let path = link.to_str().unwrap();
        publish(journal.path(), path, Some(b"first")).unwrap();
        assert_eq!(fs::read(&real).unwrap(), b"first");
        let record = interrupted(journal.path(), real.to_str().unwrap(), b"second");
        assert!(publish(journal.path(), path, None).unwrap());
        assert_eq!(fs::read(&real).unwrap(), b"second");
        assert!(!record.exists());
        assert!(link.is_symlink() && middle.is_symlink());
        fs::remove_file(&real).unwrap();
        symlink("link", &real).unwrap();
        assert!(publish(journal.path(), path, Some(b"loop")).is_err());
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
        let (_, _, wrong, _) = entry(root, &other).unwrap();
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
        let result = install(&target, MISSING, |out| {
            out.write_all(b"staged")?;
            fs::write(&target, b"other")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"other");
    }

    #[test]
    fn explicit_retry_supersedes_pending_and_recovery_protects_late_arrivals() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let path = dir.path().join("out.aep");
        let path = path.to_str().unwrap();
        let record = interrupted(root, path, b"export");
        // Crash after prepare must not wedge the next save: newer explicit
        // bytes supersede the pending record.
        publish(root, path, Some(b"different")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"different");
        assert!(!record.exists());
        let record = interrupted(root, path, b"export");
        fs::write(path, b"other").unwrap();
        assert!(publish(root, path, None).is_err());
        assert_eq!(fs::read(path).unwrap(), b"other");
        assert!(record.exists());
        fs::remove_file(path).unwrap();
        // Explicit bytes also un-wedge a record whose destination moved on.
        publish(root, path, Some(b"export")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"export");
        publish(root, path, Some(b"next")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"next");
        assert!(!record.exists());
    }
    #[test]
    fn explicit_retry_with_damaged_payload_succeeds_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xml");
        let path = path.to_str().unwrap();
        fs::write(path, b"prior").unwrap();
        let record = interrupted(journal.path(), path, b"timeline");
        let len = record.metadata().unwrap().len();
        File::options().write(true).open(&record).unwrap().set_len(len - 1).unwrap();
        publish(journal.path(), path, Some(b"timeline")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"timeline");
        assert!(!record.exists());
    }

    #[test]
    fn bare_filename_resolves_to_an_absolute_staging_parent() {
        let journal = tempfile::tempdir().unwrap();
        let (dir, absolute, _, _) = entry(journal.path(), Path::new("bare-frame.png")).unwrap();
        assert!(absolute.is_absolute());
        assert_eq!(absolute.parent(), Some(dir.as_path()));
        assert_eq!(absolute.file_name().unwrap(), "bare-frame.png");
        assert_eq!(dir, std::env::current_dir().unwrap().canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn writes_and_recovery_go_through_a_symlink_to_one_record() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let real = dir.path().join("real.ecproj");
        let link = dir.path().join("link.ecproj");
        fs::write(&real, b"saved").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // Interrupted save journalled under the real path...
        let record = interrupted(root, real.to_str().unwrap(), b"recovered");
        // ...recovers when reopened through the link, which survives.
        assert!(publish(root, link.to_str().unwrap(), None).unwrap());
        assert_eq!(fs::read(&real).unwrap(), b"recovered");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(!record.exists());
        // And a fresh save through the link replaces the target, not the link.
        publish(root, link.to_str().unwrap(), Some(b"next")).unwrap();
        assert_eq!(fs::read(&real).unwrap(), b"next");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        // A dangling link creates its target.
        let dangling = dir.path().join("dangling.ecproj");
        let created = dir.path().join("created.ecproj");
        std::os::unix::fs::symlink(&created, &dangling).unwrap();
        publish(root, dangling.to_str().unwrap(), Some(b"made")).unwrap();
        assert_eq!(fs::read(&created).unwrap(), b"made");
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
    }
}
