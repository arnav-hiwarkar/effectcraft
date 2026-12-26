//! A synchronous movie has the same publication barrier as the write worker.
//! Record the first failure even if an encoder discards its trailer result.
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::sync::Arc;

use super::worker::Completion;

pub(crate) struct Movie {
    file: BufWriter<File>,
    completion: Arc<Completion>,
    sparse_append: bool,
    position: Option<u64>,
}

// Check whole blocks, including hidden RGB under transparent alpha. A
// nearly black pixel, dither or row padding must survive byte for byte.
const BLOCK: usize = 64 * 1024;
static ZERO: [u8; BLOCK] = [0; BLOCK];

pub(super) enum Run {
    Data(usize),
    Hole(usize),
}

/// Stop looking for the first zero block beyond what a short writer
/// can accept. Once found at the start, coalesce the whole gap in one
/// command. A dense frame must take a linear scan even with short writes.
pub(super) fn leading_run(bytes: &[u8], capacity: usize) -> Run {
    let mut blocks = bytes.chunks_exact(BLOCK);
    let limit = capacity.div_ceil(BLOCK);
    let first = blocks.by_ref().take(limit).position(|block| block == ZERO.as_slice());
    match first {
        None => Run::Data(bytes.len()),
        Some(0) => Run::Hole((1 + blocks.take_while(|block| *block == ZERO.as_slice()).count()) * BLOCK),
        Some(index) => Run::Data(index * BLOCK),
    }
}

impl Movie {
    pub(super) fn new(file: BufWriter<File>, completion: Arc<Completion>, sparse_append: bool) -> Self {
        Self { file, completion, sparse_append, position: None }
    }

    pub(super) fn finish(mut self) -> io::Result<u64> {
        self.flush()?;
        self.completion.finish(self.file.into_inner().map_err(|error| error.into_error())?)
    }
}

impl Write for Movie {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let run = if self.sparse_append && bytes.len() >= BLOCK { leading_run(bytes, bytes.len()) } else { Run::Data(bytes.len()) };
        let bytes = match run {
            Run::Data(n) => &bytes[..n],
            Run::Hole(n) => {
                // Seeking alone would not extend EOF if this were the final
                // write. Anchor the last byte and retry it separately so an
                // interruption cannot advance the file offset twice.
                let last = self.completion.attempt(|| self.file.seek(SeekFrom::Current((n - 1) as i64)))?;
                self.completion.attempt(|| self.file.write_all(&[0]))?;
                self.position = last.checked_add(1);
                return Ok(n);
            }
        };
        let n = self.completion.attempt(|| {
            let n = self.file.write(bytes)?;
            if n == 0 && !bytes.is_empty() {
                return Err(io::ErrorKind::WriteZero.into());
            }
            Ok(n)
        })?;
        self.position = self.position.and_then(|at| at.checked_add(n as u64));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.completion.attempt(|| self.file.flush())
    }
}

impl Seek for Movie {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // A private stage has one writer. Its initial offset can be
        // nonzero in a journal, so learn it on the first query.
        let at = if pos == SeekFrom::Current(0) {
            self.completion.attempt(|| match self.position {
                Some(at) => Ok(at),
                None => self.file.stream_position(),
            })?
        } else {
            // Header patches must overwrite even nonzero bytes with zero.
            self.sparse_append = false;
            self.completion.attempt(|| self.file.seek(pos))?
        };
        self.position = Some(at);
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_dense_sample_stays_whole_and_a_single_nonzero_byte_splits_a_hole() {
        let mut sample = vec![7; 5 * BLOCK + 1];
        assert!(matches!(leading_run(&sample, sample.len()), Run::Data(n) if n == sample.len()));
        sample[BLOCK..].fill(0);
        sample[4 * BLOCK - 1] = 1;
        assert!(matches!(leading_run(&sample, sample.len()), Run::Data(n) if n == BLOCK));
        assert!(matches!(leading_run(&sample[BLOCK..], BLOCK), Run::Hole(n) if n == 2 * BLOCK));
        assert!(matches!(leading_run(&sample[3 * BLOCK..], sample.len()), Run::Data(n) if n == BLOCK));
    }

    #[test]
    fn querying_sample_offsets_preserves_buffering_and_poisoned_seeks() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"prior").unwrap();
        let mut writer = Movie::new(BufWriter::new(file.try_clone().unwrap()), Arc::default(), false);
        let start = writer.stream_position().unwrap();
        writer.write_all(b"header").unwrap();
        assert_eq!(writer.stream_position().unwrap(), start + 6);
        assert_eq!(file.metadata().unwrap().len(), 5);
        writer.seek(SeekFrom::Current(-2)).unwrap();
        writer.write_all(b"X").unwrap();
        assert_eq!(writer.stream_position().unwrap(), start + 5);
        let failure = writer.seek(SeekFrom::Current(-100)).unwrap_err();
        assert_eq!(writer.stream_position().unwrap_err().kind(), failure.kind());
        assert!(writer.finish().is_err());
    }

    #[test]
    fn a_sparse_movie_preserves_offsets_zero_patches_and_the_final_gap() {
        let mut file = tempfile::tempfile().unwrap();
        let mut writer = Movie::new(BufWriter::new(file.try_clone().unwrap()), Arc::default(), true);
        let mut sample = vec![0; 6 * BLOCK];
        sample[BLOCK..2 * BLOCK].fill(0x5a);
        sample[3 * BLOCK + 1] = 1;
        let mut expected = b"header".to_vec();
        writer.write_all(&expected).unwrap();
        assert_eq!(writer.stream_position().unwrap(), expected.len() as u64);
        writer.write_all(&sample).unwrap();
        expected.extend_from_slice(&sample);
        assert_eq!(writer.seek(SeekFrom::End(0)).unwrap(), expected.len() as u64);
        let patch = b"header".len() + BLOCK;
        writer.seek(SeekFrom::Start(patch as u64)).unwrap();
        writer.write_all(&ZERO).unwrap();
        expected[patch..patch + BLOCK].fill(0);
        assert_eq!(writer.finish().unwrap(), expected.len() as u64);
        file.rewind().unwrap();
        let mut actual = Vec::new();
        file.read_to_end(&mut actual).unwrap();
        assert!(actual == expected);
    }
}
