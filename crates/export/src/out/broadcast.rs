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
        // The progressive muxer trusts a successful absolute seek before
        // patching mdat. Never propagate a misplaced patch to the copies.
        if let SeekFrom::Start(expected) = pos
            && offset != expected
        {
            return Err(io::Error::other("primary movie seek diverged"));
        }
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
    fn mp4_finish_rejects_a_short_primary_seek_before_patching_any_copy() {
        use craft_media::isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
        use std::io::Cursor;

        struct Primary(Cursor<Vec<u8>>, bool);

        impl Write for Primary {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.write(&bytes[..bytes.len().min(2)])
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl Seek for Primary {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::Start(at) if self.1 && at < self.0.position() => self.0.seek(SeekFrom::Start(at.saturating_sub(1))),
                    _ => self.0.seek(pos),
                }
            }
        }

        for short in [false, true] {
            let mut primary = Primary(Cursor::new(Vec::new()), short);
            let mut copy = Cursor::new(Vec::new());
            let out = Broadcast { first: &mut primary, copies: vec![&mut copy] };
            let mut mux = Mp4Writer::new(out, WriterOptions::new(Brand::Mp4)).unwrap();
            let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: 48_000.0 };
            let track = mux.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48_000)).unwrap();
            mux.write_sample(track, WriteSample { data: &[1, 2, 3, 4], duration: 1, composition_offset: 0, is_sync: true }).unwrap();
            assert_eq!(mux.finish().is_err(), short);
            assert_eq!(primary.0.get_ref(), copy.get_ref());
            if short {
                assert!(primary.0.position() < copy.position());
            }
        }
    }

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
