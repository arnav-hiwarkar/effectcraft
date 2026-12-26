//! Compare a single movie against its fresh journal before writing.
//! For a changed raw movie the first image is the staged movie and the
//! second is the entire locked original, including logical zeroes.
//! Both publication and rollback may skip equal blocks. The complete
//! second image remains available if recovery fails.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::unix::fs::FileExt;

use super::{Install, OutputVersion, scan_version, snapshot};

const MAX_RUNS: usize = 4096;
static ZERO: [u8; 64 * 1024] = [0; 64 * 1024];

/// Positional reads leave the journal at its append point for a normal
/// backup after a mismatch. Never infer equality from a hash or timestamp.
pub(super) fn identical(dst: &mut File, spool: &File, staged: u64) -> io::Result<Option<OutputVersion>> {
    let mut scratch = vec![0; ZERO.len()];
    let mut offset = 0;
    let version = scan_version(dst, |bytes| {
        if bytes.len() as u64 > staged - offset {
            return Ok(false);
        }
        scratch.resize(bytes.len(), 0);
        spool.read_exact_at(&mut scratch, offset)?;
        offset += bytes.len() as u64;
        Ok(scratch == bytes)
    })?;
    Ok(version.filter(|saved| saved.len == staged))
}

struct Backup<'a> {
    spool: &'a File,
    staged: u64,
    offset: u64,
    scratch: Vec<u8>,
    changes: Option<Vec<Range<u64>>>,
}

impl Backup<'_> {
    fn compare(&mut self, bytes: &[u8], end: u64) -> io::Result<()> {
        let Some(changes) = &mut self.changes else { return Ok(()) };
        if end > self.staged {
            self.changes = None;
            return Ok(());
        }
        self.scratch.resize(bytes.len(), 0);
        self.spool.read_exact_at(&mut self.scratch, self.offset)?;
        if self.scratch == bytes {
            return Ok(());
        }
        if let Some(last) = changes.last_mut().filter(|run| run.end == self.offset) {
            last.end = end;
        } else if changes.len() < MAX_RUNS {
            changes.push(self.offset..end);
        } else {
            // Fragmented differences can make seeking costlier than a copy.
            self.changes = None;
        }
        Ok(())
    }
}

impl Write for Backup<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let end = self.offset.checked_add(bytes.len() as u64).ok_or(io::ErrorKind::FileTooLarge)?;
        let at = self.staged.checked_add(self.offset).ok_or(io::ErrorKind::FileTooLarge)?;
        if ZERO.get(..bytes.len()) != Some(bytes) {
            self.spool.write_all_at(bytes, at)?;
        }
        self.compare(bytes, end)?;
        self.offset = end;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn backup(dst: &mut File, spool: &File, staged: u64) -> io::Result<(OutputVersion, Install)> {
    // Positional I/O keeps the staged read and recovery write independent
    // even though cloned journal descriptors share their file cursor.
    let changes = (dst.metadata()?.len() == staged).then(Vec::new);
    let mut backup = Backup { spool, staged, offset: 0, scratch: Vec::new(), changes };
    let version = snapshot(dst, &mut backup)?;
    let end = staged.checked_add(version.len).ok_or(io::ErrorKind::FileTooLarge)?;
    // A zero tail has no write to establish its logical end.
    spool.set_len(end)?;
    spool.sync_data()?;
    let plan = match backup.changes {
        Some(changes) if version.len == staged => Install::Changes(changes),
        _ => Install::Whole(0..staged),
    };
    Ok((version, plan))
}

pub(super) fn install(dst: &mut File, spool: &mut File, changes: Vec<Range<u64>>) -> io::Result<()> {
    copy_ranges(dst, spool, 0, changes)
}

pub(super) fn copy_ranges(dst: &mut File, spool: &mut File, base: u64, changes: Vec<Range<u64>>) -> io::Result<()> {
    for range in changes {
        dst.seek(SeekFrom::Start(range.start))?;
        spool.seek(SeekFrom::Start(base.checked_add(range.start).ok_or(io::ErrorKind::FileTooLarge)?))?;
        let len = range.end - range.start;
        if io::copy(&mut (&mut *spool).take(len), dst)? != len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short movie patch"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::{Written, install as publish};
    use super::*;

    fn stage(path: &Path, old: &[u8], new: &[u8]) -> Written {
        fs::write(path, old).unwrap();
        let mut files = Written::default();
        let mut movie = files.stage_movie(path.to_str().unwrap(), true, true).unwrap();
        movie.write_all(new).unwrap();
        // Exercise the muxer's final size fixup after a sparse append.
        movie.rewind().unwrap();
        movie.write_all(&new[..4]).unwrap();
        assert_eq!(movie.finish().unwrap(), new.len() as u64);
        assert!(fs::read(path).unwrap() == old);
        files
    }

    fn images() -> (Vec<u8>, Vec<u8>) {
        let n = ZERO.len();
        let mut old = vec![0; 64 * n + 13];
        old[..4].copy_from_slice(b"head");
        old[n - 1] = 1;
        old[2 * n] = 2;
        old[18 * n] = 3;
        let mut new = old.clone();
        new[2 * n] = 0;
        new[3 * n] = 4;
        new[50 * n + 1] = 5;
        (old, new)
    }

    #[test]
    fn equal_movie_reuses_the_synced_stage_but_a_last_byte_edit_needs_full_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let old = vec![0x73; ZERO.len() * 3 + 17];
        for changed in [false, true] {
            fs::write(&path, &old).unwrap();
            let mut new = old.clone();
            if changed {
                *new.last_mut().unwrap() ^= 1;
            }
            let mut files = Written::default();
            let mut out = files.movie(path.to_str().unwrap(), false).unwrap();
            out.write_all(&new).unwrap();
            out.finish().unwrap();
            files
                .publish_using(
                    None,
                    |_| {},
                    |dst, spool, plan| {
                        let len = new.len() as u64;
                        if changed {
                            assert!(matches!(&plan, Install::Whole(_)));
                            let mut recovery = vec![0; old.len()];
                            spool.read_exact_at(&mut recovery, len)?;
                            assert!(recovery == old);
                        } else {
                            assert!(matches!(&plan, Install::Changes(ranges) if ranges.is_empty()));
                            assert_eq!(spool.metadata()?.len(), len);
                        }
                        publish(dst, spool, plan)
                    },
                )
                .unwrap();
            assert!(fs::read(&path).unwrap() == new);
        }
    }

    #[test]
    fn matching_staged_bytes_cannot_hide_an_edit_after_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late.webm");
        fs::write(&path, b"old").unwrap();
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let mut files = Written::default();
        let mut out = files.movie(path.to_str().unwrap(), false).unwrap();
        out.write_all(b"new").unwrap();
        out.finish().unwrap();
        fs::write(&path, b"new").unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        assert!(files.publish(None).is_err());
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn writes_only_changed_blocks_and_keeps_both_complete_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry.mov");
        let (old, new) = images();
        let mut files = stage(&path, &old, &new);
        let inode = fs::metadata(&path).unwrap().ino();
        files
            .publish_using(
                None,
                |_| {},
                |dst, spool, plan| {
                    let Install::Changes(ranges) = &plan else { panic!("expected a patch") };
                    assert!(ranges.len() > 1);
                    assert!(ranges.iter().map(|r| r.end - r.start).sum::<u64>() < new.len() as u64 / 10);
                    let mut journal = Vec::new();
                    spool.rewind()?;
                    spool.read_to_end(&mut journal)?;
                    assert!(journal[..new.len()] == new && journal[new.len()..] == old);
                    publish(dst, spool, plan)
                },
            )
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert!(fs::read(&path).unwrap() == new);
    }

    #[test]
    fn a_short_patch_or_late_stop_restores_the_full_sparse_original() {
        for stop_after_copy in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("retry.mov");
            let (old, new) = images();
            let mut files = stage(&path, &old, &new);
            let stop = AtomicBool::new(false);
            let result = files.publish_using(
                Some(&stop),
                |_| {},
                |dst, spool, plan| {
                    let Install::Changes(mut ranges) = plan else { panic!("expected a patch") };
                    if stop_after_copy {
                        install(dst, spool, ranges)?;
                        stop.store(true, Ordering::Relaxed);
                        Ok(())
                    } else {
                        ranges.truncate(1);
                        install(dst, spool, ranges)?;
                        assert!(fs::read(&path)? != old);
                        Err(io::ErrorKind::StorageFull.into())
                    }
                },
            );
            if stop_after_copy {
                assert!(matches!(result, Err(crate::ExportError::Cancelled)));
            } else {
                assert!(matches!(result, Err(crate::ExportError::Io(_))));
            }
            assert!(fs::read(path).unwrap() == old);
        }
    }

    #[test]
    fn no_change_does_not_rewrite_and_a_late_same_length_edit_is_preserved() {
        for edit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("retry.mov");
            let (old, new) = images();
            let mut files = stage(&path, &old, &old);
            if edit {
                let stamp = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, &new).unwrap();
                File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
            }
            let result = files.publish_using(
                None,
                |_| {},
                |dst, spool, plan| {
                    assert!(!edit);
                    assert!(matches!(&plan, Install::Changes(ranges) if ranges.is_empty()));
                    publish(dst, spool, plan)
                },
            );
            assert_eq!(result.is_err(), edit);
            assert!(fs::read(path).unwrap() == if edit { new } else { old });
        }
    }

    #[test]
    fn cancelling_an_identical_retry_never_rewrites_the_locked_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unchanged.mov");
        let (old, _) = images();
        let mut files = stage(&path, &old, &old);
        let stop = AtomicBool::new(false);
        let stamp = std::time::SystemTime::UNIX_EPOCH;
        let result = files.publish_using(
            Some(&stop),
            |_| {},
            |dst, spool, plan| {
                assert!(matches!(&plan, Install::Changes(ranges) if ranges.is_empty()));
                publish(dst, spool, plan)?;
                dst.set_modified(stamp)?;
                stop.store(true, Ordering::Relaxed);
                Ok(())
            },
        );
        assert!(matches!(result, Err(crate::ExportError::Cancelled)));
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), stamp);
        assert!(fs::read(path).unwrap() == old);
    }

    #[test]
    fn length_changes_fall_back_to_truncating_or_extending_the_movie() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry.mov");
        let (old, mut new) = images();
        new.truncate(new.len() / 2);
        for (from, to) in [(&old, &new), (&new, &old)] {
            stage(&path, from, to).publish(None).unwrap();
            assert!(fs::read(&path).unwrap() == *to);
        }
    }
}
