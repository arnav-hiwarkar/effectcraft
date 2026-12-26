//! Progressive MP4/MOV remains the default. Fragmentation changes the
//! container only, after encoder selection, cache replay and track edits.
use std::io::{self, Read, Seek, Write};
use std::sync::Mutex;

use craft_media::isobmff::{Error, FragmentedWriter, Mp4Writer, Result, TrackConfig, WriteSample, WriterOptions};

use crate::{ExportError, Job, OutputFormat, wants_audio};

/// Optional early access to a fragmented MP4, alongside the ordinary final
/// destination. The exporter calls these methods serially with backpressure.
/// Bytes are provisional until the entire export succeeds. A failure aborts
/// the staged file. Discard any uncommitted tail before retrying. Each new
/// export emits the initialization segment and starts at sample zero again.
pub trait FragmentStream: Send + Sync {
    /// Accept all bytes or fail. One callback can be less than a box.
    fn bytes(&self, data: &[u8]) -> io::Result<()>;

    /// The initialization segment (zero) or a complete media fragment has
    /// arrived. The count is cumulative in decode order. A continuation
    /// fragment can require earlier pictures for independent decoding.
    fn checkpoint(&self, samples: u64) -> io::Result<()>;

    /// All samples have been muxed. Publication and final source checks
    /// can still fail. Only the export result authorizes final delivery.
    fn finish(&self) -> io::Result<()> {
        Ok(())
    }
}

/// A single retry of a failed stream. Regenerate the movie into a fresh
/// stage, verifying the acknowledged prefix before sending any new bytes.
/// The receiver must have discarded its unacknowledged tail. The reader
/// must start at byte zero and cover exactly those same acknowledged bytes.
/// Create a new adapter per attempt, even after failure.
pub struct ResumingStream<'a, R> {
    prefix: Mutex<Option<io::Take<R>>>,
    samples: u64,
    suffix: &'a dyn FragmentStream,
}

impl<'a, R: Read + Send> ResumingStream<'a, R> {
    /// Supply the byte length and cumulative sample count recorded together
    /// by a successful checkpoint. A zero count denotes the init segment.
    pub fn new(reader: R, bytes: u64, samples: u64, suffix: &'a dyn FragmentStream) -> Self {
        Self { prefix: Mutex::new(Some(reader.take(bytes))), samples, suffix }
    }

    fn prefix(&self) -> io::Result<std::sync::MutexGuard<'_, Option<io::Take<R>>>> {
        self.prefix.lock().map_err(|_| io::Error::other("MP4 prefix verification interrupted"))
    }
}

impl<R: Read + Send> FragmentStream for ResumingStream<'_, R> {
    fn bytes(&self, data: &[u8]) -> io::Result<()> {
        let mut state = self.prefix()?;
        let Some(prior) = state.as_mut() else {
            drop(state);
            return self.suffix.bytes(data);
        };
        let mut scratch = [0; 8192];
        for chunk in data.chunks(scratch.len()) {
            let expected = &mut scratch[..chunk.len()];
            prior.read_exact(expected)?;
            if expected != chunk {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "MP4 stream changed before resume checkpoint"));
            }
        }
        Ok(())
    }

    fn checkpoint(&self, samples: u64) -> io::Result<()> {
        let mut state = self.prefix()?;
        let Some(prior) = state.as_ref() else {
            drop(state);
            return self.suffix.checkpoint(samples);
        };
        if samples > self.samples || (samples == self.samples) != (prior.limit() == 0) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "MP4 resume byte and sample boundaries disagree"));
        }
        if samples == self.samples {
            *state = None;
        }
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        if self.prefix()?.is_some() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "MP4 ended before resume checkpoint"));
        }
        self.suffix.finish()
    }
}

/// Enable forward-only MP4 muxing. Leave `stream` unset for file output
/// alone. Existing whole-file sinks retain their usual delivery semantics.
#[derive(Clone, Copy, Default)]
pub struct FragmentedMp4<'a> {
    pub stream: Option<&'a dyn FragmentStream>,
}

/// Let the first picture reach a live reader before the next render window.
/// Only shorten startup for built-in encoders that return a packet on the
/// first submission. Auto still gets its original calibration batch.
pub(super) fn opening_end(job: &crate::Cx, external: bool, run_end: u64) -> u64 {
    if job.options.fragmented_mp4.is_some_and(|mode| mode.stream.is_some())
        && !external
        && matches!(job.output.format, OutputFormat::Hevc | OutputFormat::Av1)
        && job.choice().is_some()
    {
        run_end.min(1)
    } else {
        run_end
    }
}

pub(crate) fn validate(job: &Job, total: u64) -> crate::Result<()> {
    if job.options.fragmented_mp4.is_none() {
        return Ok(());
    }
    if !matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1) || job.options.staged_timeline {
        return Err(ExportError::Unsupported("Fragmented delivery requires an MP4 export outside timeline staging".into()));
    }
    // The pinned fragmented writer omits roll groups. Do not lose the
    // AAC priming contract or silently discard a requested audio track.
    if wants_audio(job) {
        return Err(ExportError::Unsupported("Fragmented MP4 requires video only. Use progressive MP4 for AAC audio".into()));
    }
    if !(1..=u64::from(u32::MAX)).contains(&total) {
        return Err(ExportError::Unsupported("Frame count outside the fragmented MP4 sequence range".into()));
    }
    Ok(())
}

// craft-media retains one copy of each pending sample and builds two moof
// tables at flush. Bound descriptors separately from compressed payload.
const PAYLOAD: usize = 16 << 20;
const SAMPLES: usize = 120;

struct Forward<'a, W> {
    out: W,
    stream: Option<&'a dyn FragmentStream>,
}

impl<W: Write> Write for Forward<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.out.write(bytes)?;
        if n != 0
            && let Some(stream) = self.stream
        {
            // The file already accepted this prefix. Even Interrupted from
            // the observer must be terminal or write_all duplicates it.
            stream.bytes(&bytes[..n]).map_err(io::Error::other)?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

struct Fragments<'a, W: Write> {
    writer: FragmentedWriter<Forward<'a, W>>,
    stream: Option<&'a dyn FragmentStream>,
    expected: u64,
    seen: u64,
    pending: usize,
    bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    _permit: Option<crate::credits::Permit>,
}

impl<W: Write> Fragments<'_, W> {
    fn flush(&mut self) -> Result<()> {
        self.writer.flush_fragment()?;
        if let Some(stream) = self.stream {
            stream.checkpoint(self.seen)?;
        }
        self.pending = 0;
        self.bytes = 0;
        Ok(())
    }

    fn push(&mut self, track: usize, sample: WriteSample<'_>) -> Result<()> {
        if self.seen >= self.expected || sample.duration == 0 || sample.data.is_empty() || (self.seen == 0 && !sample.is_sync) {
            return Err(Error::Mux("invalid fragmented MP4 video sample or count".into()));
        }
        let bytes = sample.data.len();
        if bytes > PAYLOAD {
            return Err(Error::TooLarge("fragmented MP4 sample exceeds 16 MiB"));
        }
        if self.pending != 0 && (sample.is_sync || bytes > PAYLOAD - self.bytes) {
            self.flush()?;
        }
        self.writer.write_sample(track, sample)?;
        self.seen += 1;
        self.pending += 1;
        self.bytes += bytes;
        if self.seen == 1 || self.pending == SAMPLES || self.bytes == PAYLOAD {
            self.flush()?;
        }
        Ok(())
    }
}

enum Layout<'a, W: Write + Seek> {
    Progressive(Mp4Writer<W>),
    Fragmented(Box<Fragments<'a, W>>),
}

pub(super) struct Mux<'a, W: Write + Seek>(Layout<'a, W>);

impl<'a, W: Write + Seek> Mux<'a, W> {
    pub(super) fn new(out: W, mut opts: WriterOptions, layout: Option<FragmentedMp4<'a>>, expected: u64) -> Result<Self> {
        let Some(FragmentedMp4 { stream }) = layout else {
            return Mp4Writer::new(out, opts).map(|writer| Self(Layout::Progressive(writer)));
        };
        #[cfg(not(target_arch = "wasm32"))]
        let permit = if crate::credits::enabled() {
            Some(crate::credits::try_acquire(crate::credits::Stage::Mux, PAYLOAD + (64 << 10)).ok_or(Error::TooLarge("fragment mux credits unavailable"))?)
        } else {
            None
        };
        opts.compatible_brands.push(*b"iso6");
        Ok(Self(Layout::Fragmented(Box::new(Fragments {
            writer: FragmentedWriter::new(Forward { out, stream }, opts),
            stream,
            expected,
            seen: 0,
            pending: 0,
            bytes: 0,
            #[cfg(not(target_arch = "wasm32"))]
            _permit: permit,
        }))))
    }

    pub(super) fn add_track(&mut self, cfg: TrackConfig) -> Result<usize> {
        match &mut self.0 {
            Layout::Progressive(writer) => writer.add_track(cfg),
            Layout::Fragmented(f) => {
                let track = f.writer.add_track(cfg)?;
                // Publish the empty sample tables and mvex immediately.
                f.flush()?;
                Ok(track)
            }
        }
    }

    pub(super) fn audio(&mut self) -> crate::Result<&mut Mp4Writer<W>> {
        match &mut self.0 {
            Layout::Progressive(writer) => Ok(writer),
            Layout::Fragmented(_) => Err(ExportError::Unsupported("Fragmented MP4 cannot carry AAC roll groups".into())),
        }
    }

    pub(super) fn write_sample(&mut self, track: usize, sample: WriteSample<'_>) -> Result<()> {
        match &mut self.0 {
            Layout::Progressive(writer) => writer.write_sample(track, sample),
            Layout::Fragmented(f) => f.push(track, sample),
        }
    }

    pub(super) fn finish(self) -> Result<W> {
        match self.0 {
            Layout::Progressive(writer) => writer.finish(),
            Layout::Fragmented(mut f) => {
                if f.seen != f.expected {
                    return Err(Error::Mux("incomplete fragmented MP4 video".into()));
                }
                if f.pending != 0 {
                    f.flush()?;
                }
                let out = f.writer.finish()?.out;
                if let Some(stream) = f.stream {
                    stream.finish()?;
                }
                Ok(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_observer_cannot_replay_an_accepted_short_write() {
        #[derive(Default)]
        struct Short(Vec<u8>);

        impl Write for Short {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let n = bytes.len().min(2);
                self.0.extend_from_slice(&bytes[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        #[derive(Default)]
        struct Interrupted(Mutex<Vec<u8>>);

        impl FragmentStream for Interrupted {
            fn bytes(&self, bytes: &[u8]) -> io::Result<()> {
                let mut received = self.0.lock().unwrap();
                let first = received.is_empty();
                received.extend_from_slice(bytes);
                if first {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Ok(())
            }

            fn checkpoint(&self, _: u64) -> io::Result<()> {
                Ok(())
            }
        }

        let stream = Interrupted::default();
        let mut writer = Forward { out: Short::default(), stream: Some(&stream) };
        assert!(writer.write_all(b"payload").is_err());
        assert_eq!(writer.out.0, b"pa");
        assert_eq!(stream.0.into_inner().unwrap(), b"pa");
    }
}
