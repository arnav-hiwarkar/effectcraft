//! Write once to a contiguous run of identical movie files or clusters.
//! A failed copy and its suffix leave the run permanently. Finishing the
//! remaining prefix must never replay bytes already accepted by a writer.

use std::io::{self, Seek, SeekFrom, Write};

pub(crate) struct Broadcast<W, C = W> {
    pub first: W,
    pub copies: Vec<C>,
}

impl<W, C> Broadcast<W, C> {
    fn replicate(&mut self, mut send: impl FnMut(&mut C) -> io::Result<()>) {
        for (i, copy) in self.copies.iter_mut().enumerate() {
            if let Err(e) = send(copy) {
                log::info!("queue fanout abandoned a movie copy: {e}");
                self.copies.truncate(i);
                break;
            }
        }
    }
}

impl<W: Write, C: Write> Write for Broadcast<W, C> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.first.write(bytes)?;
        self.replicate(|copy| copy.write_all(&bytes[..n]));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.first.flush()?;
        self.replicate(Write::flush);
        Ok(())
    }
}

impl<W: Seek, C: Seek> Seek for Broadcast<W, C> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // The muxer patches earlier boxes. Only the leader resolves relative
        // positions, so every surviving file receives the same patch offset.
        let offset = self.first.seek(pos)?;
        // A position query moves no cursor. Avoid turning one query into a
        // blocking flush of every worker. Finish still fences each stream.
        if pos == SeekFrom::Current(0) {
            return Ok(offset);
        }
        self.replicate(|copy| match copy.seek(SeekFrom::Start(offset))? {
            actual if actual == offset => Ok(()),
            _ => Err(io::Error::other("movie copy seek diverged")),
        });
        Ok(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_and_interrupted_writes_preserve_only_a_complete_prefix() {
        struct Sink {
            data: Vec<u8>,
            width: usize,
            room: usize,
            interrupted: bool,
        }

        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if self.room == 0 {
                    return Err(io::Error::other("full"));
                }
                let n = self.width.min(self.room).min(bytes.len());
                self.data.extend_from_slice(&bytes[..n]);
                self.room -= n;
                Ok(n)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let sink = |width, room| Sink { data: vec![], width, room, interrupted: false };
        let bytes = b"cluster header and payload";
        let mut first = sink(4, bytes.len());
        let mut second = sink(3, bytes.len());
        let mut full = sink(2, 5);
        let mut later = sink(1, bytes.len());
        let mut out = Broadcast { first: &mut first, copies: vec![&mut second, &mut full, &mut later] };
        out.write_all(bytes).unwrap();
        out.flush().unwrap();
        assert_eq!(out.copies.len(), 1);
        assert_eq!(first.data.as_slice(), bytes);
        assert_eq!(second.data.as_slice(), bytes);
        assert!(full.data.len() < bytes.len() && bytes.starts_with(&full.data));
        assert!(later.data.len() < full.data.len() && bytes.starts_with(&later.data));
    }
}
