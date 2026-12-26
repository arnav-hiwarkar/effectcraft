//! One raw movie in a fresh journal. The first image is the staged movie,
//! the second is the entire locked original, including logical zeroes.
//! Only the successful in-place copy may skip equal blocks. Rollback can
//! always restore the complete second image with the ordinary copier.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::unix::fs::FileExt;

use super::{Install, OutputVersion, snapshot};

const MAX_RUNS: usize = 4096;
static ZERO: [u8; 64 * 1024] = [0; 64 * 1024];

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
    for range in changes {
        dst.seek(SeekFrom::Start(range.start))?;
        spool.seek(SeekFrom::Start(range.start))?;
        let len = range.end - range.start;
        if io::copy(&mut (&mut *spool).take(len), dst)? != len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short movie patch"));
        }
    }
    Ok(())
}
