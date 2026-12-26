//! Reserve only the new suffix of a video exchange. A sparse file length
//! alone cannot tell us whether a mapped writer will have space later.
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::time::Instant;

const CHUNK: u64 = 1 << 20;

#[cfg(target_os = "linux")]
fn allocate(file: &File, offset: u64, bytes: u64) -> io::Result<bool> {
    use rustix::fs::{FallocateFlags, fallocate};
    use rustix::io::Errno;

    // Default mode extends the file and newly allocated space reads as
    // zero. Never mask a capacity, quota or I/O failure with sparse growth.
    match fallocate(file, FallocateFlags::empty(), offset, bytes) {
        Ok(()) => Ok(true),
        Err(Errno::NOTSUP | Errno::NOSYS | Errno::PERM | Errno::INVAL | Errno::INTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn allocate(_: &File, _: u64, _: u64) -> io::Result<bool> {
    Ok(false)
}

#[derive(Default)]
pub(super) struct Growth {
    zeros: Vec<u8>,
    allocated: u64,
    written: u64,
}

impl Growth {
    pub(super) fn report(&self, started: Instant) {
        if self.allocated != 0 || self.written != 0 {
            log::debug!(
                target: "effectcraft_helper_host",
                "video exchange reservation {} bytes allocated directly, {} bytes zero-written in {} ns",
                self.allocated,
                self.written,
                started.elapsed().as_nanos()
            );
        }
    }

    pub(super) fn extend(&mut self, file: &mut File, offset: u64, remaining: u64) -> io::Result<u64> {
        self.extend_with(file, offset, remaining, allocate)
    }

    fn extend_with(&mut self, file: &mut File, offset: u64, remaining: u64, reserve: impl FnOnce(&File, u64, u64) -> io::Result<bool>) -> io::Result<u64> {
        let bytes = remaining.min(CHUNK);
        if self.zeros.is_empty() {
            if reserve(file, offset, bytes)? {
                self.allocated += bytes;
                return Ok(bytes);
            }
            // Positioned allocation leaves the cursor behind. Seek once
            // when switching to ordinary writes, then stay on that path.
            file.seek(SeekFrom::Start(offset))?;
        }
        self.zeros.resize(bytes as usize, 0);
        file.write_all(&self.zeros)?;
        self.written += bytes;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::Exchange;
    use std::fs::OpenOptions;

    #[test]
    fn a_later_reservation_preserves_written_slots_and_zeroes_the_exact_tail() -> io::Result<()> {
        let exchange = Exchange::create()?;
        let mut file = OpenOptions::new().read(true).write(true).open(exchange.path())?;
        let prefix = b"written frame and packet";
        file.write_all(prefix)?;
        let mut at = prefix.len() as u64;
        let end = at + CHUNK + 37;
        let mut growth = Growth::default();
        while at < end {
            let n = growth.extend(&mut file, at, end - at)?;
            assert!((1..=CHUNK).contains(&n));
            at += n;
        }
        assert_eq!(growth.allocated + growth.written, end - prefix.len() as u64);
        let mut expected = prefix.to_vec();
        expected.resize(end as usize, 0);
        assert_eq!(std::fs::read(exchange.path())?, expected);
        Ok(())
    }

    #[test]
    fn falling_back_after_positioned_allocation_resumes_at_the_new_end() -> io::Result<()> {
        let exchange = Exchange::create()?;
        let mut file = OpenOptions::new().read(true).write(true).open(exchange.path())?;
        let mut growth = Growth::default();
        // Model a successful positioned reservation. The helper has since
        // populated those bytes and the host cursor still points to zero.
        file.write_all(b"live")?;
        file.rewind()?;
        let at = growth.extend_with(&mut file, 0, 4, |_, _, _| Ok(true))?;
        let n = growth.extend_with(&mut file, at, 3, |_, _, _| Ok(false))?;
        growth.extend_with(&mut file, at + n, 1, |_, _, _| panic!("retried an unsupported operation"))?;
        assert_eq!((growth.allocated, growth.written), (4, 4));
        assert_eq!(std::fs::read(exchange.path())?.as_slice(), b"live\0\0\0\0");
        Ok(())
    }

    #[test]
    fn a_capacity_failure_does_not_turn_into_a_successful_write() -> io::Result<()> {
        let exchange = Exchange::create()?;
        let mut file = OpenOptions::new().read(true).write(true).open(exchange.path())?;
        let result = Growth::default().extend_with(&mut file, 0, CHUNK, |_, _, _| Err(io::ErrorKind::StorageFull.into()));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(file.metadata()?.len(), 0);
        Ok(())
    }
}
