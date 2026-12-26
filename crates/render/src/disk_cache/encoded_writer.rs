//! Seal an owned export unit directly into the cache's exclusive staging file.
//! Only the small writes are copied. Large packets go straight to the file.

use std::fs::File;
use std::io::{self, Write};

use super::{CHECKSUM_SEED, DiskCache, EncodedUnit, EntryFiles, FORMAT_ENCODED_FILES, Kind, MAGIC, checksum_extend, history, zeroed};

const BUFFER: usize = 64 << 10;

fn buffer(size: usize) -> Option<Vec<u8>> {
    #[cfg(test)]
    if size > super::NO_SEAL_OVER.with(std::cell::Cell::get) {
        return None;
    }
    let mut buffer = zeroed(size.min(BUFFER), 0u8)?;
    buffer.clear();
    Some(buffer)
}

pub(super) fn prepare_history<'a>(
    size: usize,
    key: u128,
    history: &'a mut history::Complete,
    cache: &'a DiskCache,
) -> Option<impl FnOnce(&mut File) -> io::Result<()> + 'a> {
    let buffer = buffer(size)?;
    let mut scratch = zeroed(size.min(BUFFER), 0u8)?;
    Some(move |file: &mut File| {
        let mut stage = Stage { out: &mut *file, buffer, remaining: size, sum: CHECKSUM_SEED };
        stage.prefix(key, FORMAT_ENCODED_FILES, &history.files, history.count())?;
        history.copy(&mut scratch, |part| stage.body(part))?;
        stage.finish()?;
        if file.metadata()?.len() != size as u64 || !history.ready(cache, 0) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })
}

pub(super) fn prepare(size: usize, key: u128, format: u8, files: EntryFiles, unit: EncodedUnit) -> Option<impl FnOnce(&mut File) -> io::Result<()>> {
    let buffer = buffer(size)?;
    Some(move |file: &mut File| {
        let stage = Stage { out: &mut *file, buffer, remaining: size, sum: CHECKSUM_SEED };
        stage.seal(key, format, &files, unit)?;
        if file.metadata()?.len() != size as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })
}

struct Stage<W> {
    out: W,
    buffer: Vec<u8>,
    remaining: usize,
    sum: u64,
}

impl<W: Write> Stage<W> {
    fn drain(&mut self) -> io::Result<()> {
        self.out.write_all(&self.buffer)?;
        self.buffer.clear();
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.remaining = self.remaining.checked_sub(bytes.len()).ok_or(io::ErrorKind::InvalidData)?;
        if bytes.len() > self.buffer.capacity() - self.buffer.len() {
            self.drain()?;
        }
        if bytes.len() >= self.buffer.capacity() {
            self.out.write_all(bytes)
        } else {
            self.buffer.extend_from_slice(bytes);
            Ok(())
        }
    }

    fn body(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.append(bytes)?;
        self.sum = checksum_extend(self.sum, bytes);
        Ok(())
    }

    fn prefix(&mut self, key: u128, format: u8, files: &EntryFiles, count: u32) -> io::Result<()> {
        self.body(MAGIC)?;
        self.body(&[Kind::Encoded.tag(), format, 0, 0])?;
        files.encode_parts(|bytes| self.body(bytes))?;
        self.body(&key.to_le_bytes())?;
        self.body(&count.to_le_bytes())
    }

    fn seal(mut self, key: u128, format: u8, files: &EntryFiles, unit: EncodedUnit) -> io::Result<()> {
        self.prefix(key, format, files, unit.packets.len() as u32)?;
        for packet in unit.packets {
            self.body(&(packet.data.len() as u32).to_le_bytes())?;
            self.body(&[u8::from(packet.key)])?;
            self.body(&packet.offset.to_le_bytes())?;
            self.body(&packet.after.to_le_bytes())?;
            self.body(&packet.data)?;
        }
        self.finish()
    }

    fn finish(mut self) -> io::Result<()> {
        // The footer covers all preceding fields and never itself.
        self.append(&self.sum.to_le_bytes())?;
        if self.remaining != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.drain()?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_cache::{DiskCache, EncodedPacket, FORMAT_ENCODED_FILES, NO_MEMORY_OVER, Payload, encode_unit, encoded_payload_len, seal_format};
    use crate::reads::{FileStamp, ReadFile, ReadFiles};

    fn piece(byte: u8) -> EncodedUnit {
        let packets = [0, BUFFER - 1, BUFFER, BUFFER + 1, 19]
            .into_iter()
            .enumerate()
            .map(|(i, len)| EncodedPacket { data: vec![byte; len], key: i == 0, offset: i as i32 - 2, after: u32::MAX - i as u32 })
            .collect();
        EncodedUnit { packets }
    }

    // Exercise retry, short writes, a partial file and a failure that surfaces only on flush.
    struct Faults<W> {
        sink: W,
        interrupt: bool,
        remaining: usize,
        fail_flush: bool,
    }

    impl<W: Write> Write for Faults<W> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.interrupt) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = self.sink.write(&bytes[..bytes.len().min(317).min(self.remaining)])?;
            self.remaining -= n;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.fail_flush { Err(io::Error::other("test flush failure")) } else { self.sink.flush() }
        }
    }

    #[test]
    fn short_writes_across_source_and_packet_boundaries_match_the_original_bytes() {
        let reads: ReadFiles =
            (0..3).map(|i| ReadFile::new(format!("{i}{}", "a".repeat(BUFFER / 2)), FileStamp::Native { len: 123, modified: Some(-999) })).collect();
        let files = EntryFiles::of(&reads, None).unwrap();
        let key = 1u128 << 123;
        let unit = piece(91);
        let mut payload = Vec::new();
        files.encode(&mut payload);
        payload.extend_from_slice(&key.to_le_bytes());
        encode_unit(&mut payload, unit.clone());
        let expected = seal_format(Kind::Encoded, FORMAT_ENCODED_FILES, &payload);
        let mut bytes = Vec::new();
        let out = Faults { sink: &mut bytes, interrupt: true, remaining: usize::MAX, fail_flush: false };
        let stage = Stage { out, buffer: Vec::with_capacity(BUFFER), remaining: expected.len(), sum: CHECKSUM_SEED };
        stage.seal(key, FORMAT_ENCODED_FILES, &files, unit).unwrap();
        assert!(bytes == expected);
    }

    #[test]
    fn refusal_leaves_the_old_entry_and_a_small_reservation_can_replace_it() {
        let dir = tempfile::tempdir().unwrap();
        let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let write = |byte| Payload::Encoded(piece(byte), EntryFiles::default()).write(&dc, Kind::Encoded, 1, FORMAT_ENCODED_FILES);
        write(1);
        let before = dc.stats();
        NO_MEMORY_OVER.with(|limit| {
            let previous = limit.replace(0);
            write(2);
            limit.set(previous);
        });
        assert_eq!(dc.stats(), before);
        assert_eq!(dc.get_encoded(1), Some(piece(1)));
        NO_MEMORY_OVER.with(|limit| {
            let previous = limit.replace(BUFFER);
            write(3);
            limit.set(previous);
        });
        assert_eq!(dc.get_encoded(1), Some(piece(3)));
        let file_len = std::fs::metadata(dc.path(Kind::Encoded, 1)).unwrap().len();
        assert_eq!(dc.encoded_bytes(1), Some(file_len));
        assert!(file_len > BUFFER as u64);
    }

    #[test]
    fn partial_writes_bad_lengths_and_flush_failures_cannot_publish() {
        let dir = tempfile::tempdir().unwrap();
        let dc = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let files = EntryFiles::default();
        Payload::Encoded(piece(1), files.clone()).write(&dc, Kind::Encoded, 1, FORMAT_ENCODED_FILES);
        let path = dc.path(Kind::Encoded, 1);
        let len = encoded_payload_len(&files, &piece(2)).unwrap();
        for (planned, remaining, fail_flush) in [(len, BUFFER + 1, false), (len, usize::MAX, true), (len - 1, usize::MAX, false), (len + 1, usize::MAX, false)]
        {
            let before = dc.stats();
            dc.stage_entry(Kind::Encoded, 1, planned, |size| {
                let sources = &files;
                Some(move |file: &mut File| {
                    let out = Faults { sink: file, interrupt: false, remaining, fail_flush };
                    let stage = Stage { out, buffer: Vec::with_capacity(BUFFER), remaining: size, sum: CHECKSUM_SEED };
                    stage.seal(1, FORMAT_ENCODED_FILES, sources, piece(2))
                })
            });
            assert_eq!(dc.stats().failed, before.failed + 1);
            assert_eq!(dc.stats().writes, before.writes);
            assert_eq!(dc.get_encoded(1), Some(piece(1)));
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "a staging file was left behind");
        }
    }
}
