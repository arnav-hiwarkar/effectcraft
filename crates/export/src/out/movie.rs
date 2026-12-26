//! A synchronous movie has the same publication barrier as the write worker.
//! Record the first failure even if an encoder discards its trailer result.
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::sync::Arc;

use super::worker::Completion;

pub(crate) struct Movie {
    file: BufWriter<File>,
    completion: Arc<Completion>,
}

impl Movie {
    pub(super) fn new(file: BufWriter<File>, completion: Arc<Completion>) -> Self {
        Self { file, completion }
    }

    pub(super) fn finish(mut self) -> io::Result<u64> {
        self.flush()?;
        self.completion.finish(self.file.into_inner().map_err(|error| error.into_error())?)
    }
}

impl Write for Movie {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.completion.attempt(|| {
            let n = self.file.write(bytes)?;
            if n == 0 && !bytes.is_empty() {
                return Err(io::ErrorKind::WriteZero.into());
            }
            Ok(n)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.completion.attempt(|| self.file.flush())
    }
}

impl Seek for Movie {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.completion.attempt(|| self.file.seek(pos))
    }
}
