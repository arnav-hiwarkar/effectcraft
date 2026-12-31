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

fn resolve_target(target: &Path) -> io::Result<PathBuf> {
    let mut path = target.to_owned();
    for _ in 0..40 {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
        let absolute = dir.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        match fs::symlink_metadata(&absolute) {
            Ok(meta) if meta.is_symlink() => path = dir.join(fs::read_link(absolute)?),
            Ok(_) => return Ok(absolute),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(absolute),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many symbolic links in journal target"))
}

fn entry(root: &Path, target: &Path) -> io::Result<(PathBuf, PathBuf, Hash)> {
    let absolute = resolve_target(target)?;
    let key = Sha256::digest(absolute.as_os_str().as_encoded_bytes());
    let record = root.join(format!("v1-{key:x}.redo"));
    if absolute.starts_with(root.canonicalize()?) {
        return Err(io::Error::other("cannot publish into the journal directory"));
    }
    Ok((absolute, record, key.into()))
}

pub(super) fn publish(root: &Path, path: &str, data: Option<&[u8]>) -> io::Result<bool> {
    let (target, record, key) = entry(root, Path::new(path))?;
    let dir = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let path = target.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    if data.is_none() && !record.try_exists()? {
        return Ok(false);
    }
    // Stable across record removal and process death. Never unlink the lock.
    let lock = File::options().create(true).truncate(false).read(true).write(true).open(root.join("publish.lock"))?;
    lock.lock()?;
    let finish = || -> io::Result<()> {
        sync_dir(dir)?;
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
        finish()?;
        if installed {
            return Ok(true);
        }
    }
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

fn replay(record: &Path, key: &Hash, path: &str) -> io::Result<()> {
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
        let (_, record, key) = entry(root, Path::new(path)).unwrap();
        prepare(&record, &key, &current(path).unwrap(), bytes).unwrap();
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

        publish(journal.path(), path, Some(b"timeline")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"timeline");
        assert!(!record.exists());
    }

    #[test]
    fn bare_filename_resolves_to_an_absolute_install_path() {
        let journal = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(".").unwrap();
        let name = Path::new(file.path().file_name().unwrap());
        let (target, _, _) = entry(journal.path(), name).unwrap();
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
    fn explicit_save_supersedes_pending_export_but_recovery_protects_late_arrivals() {
        let dir = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let root = journal.path();
        let path = dir.path().join("out.aep");
        let path = path.to_str().unwrap();
        let record = interrupted(root, path, b"export");
        publish(root, path, Some(b"different")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"different");
        assert!(!record.exists());

        interrupted(root, path, b"export");
        fs::write(path, b"other").unwrap();
        assert!(publish(root, path, None).is_err());
        assert_eq!(fs::read(path).unwrap(), b"other");
        assert!(record.exists());
        publish(root, path, Some(b"export")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"export");
        assert!(!record.exists());

        fs::remove_file(path).unwrap();
        interrupted(root, path, b"export");
        publish(root, path, Some(b"export")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"export");
        publish(root, path, Some(b"next")).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"next");
        assert!(!record.exists());
    }
}
