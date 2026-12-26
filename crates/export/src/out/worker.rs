//! One ordered writer per opted-in native stream. Only the worker touches the
//! file until join. The muxer alone decides where to write and patch boxes.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use super::movie::{Run, leading_run};
use crate::credits::{self, Permit, Stage};

const BLOCK: usize = 256 * 1024;
const BLOCKS: usize = 3;
const CAPACITY: usize = BLOCK * BLOCKS;

enum Command {
    Data(Vec<u8>),
    Hole(usize),
    Flush,
    Seek(SeekFrom),
}

/// Publication also checks this latch. Dropping an encoder, even one that
/// ignored a trailer error, cannot turn an abandoned stream into a success.
#[derive(Default)]
pub(super) struct Completion {
    error: OnceLock<io::Error>,
    finished: AtomicBool,
}

impl Completion {
    fn failure(&self) -> io::Error {
        let error = self.error.get_or_init(|| io::Error::other("output worker stopped unexpectedly"));
        // An Interrupted result would make write_all retry a permanently failed worker.
        match error.kind() {
            io::ErrorKind::Interrupted => io::Error::other(error.to_string()),
            kind => io::Error::new(kind, error.to_string()),
        }
    }

    pub(super) fn attempt<T>(&self, mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        if self.error.get().is_some() {
            return Err(self.failure());
        }
        loop {
            match operation() {
                Ok(value) => return Ok(value),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let _ = self.error.set(error);
                    return Err(self.failure());
                }
            }
        }
    }

    pub(super) fn finish(&self, file: File) -> io::Result<u64> {
        let metadata = file.sync_data().and_then(|()| file.metadata()).map_err(|error| {
            let _ = self.error.set(error);
            self.failure()
        })?;
        drop(file);
        self.finished.store(true, Ordering::Release);
        Ok(metadata.len())
    }

    pub(super) fn ready(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            Ok(())
        } else if self.error.get().is_some() {
            Err(self.failure())
        } else {
            Err(io::Error::other("output stream has not finished"))
        }
    }
}

pub(crate) struct Writer {
    // Set only at creation on a new, empty raw movie stage.
    pub(super) sparse_append: bool,
    // Logical cursor including pending and in-flight blocks.
    position: Option<u64>,
    commands: Option<SyncSender<Command>>,
    free: Receiver<Vec<u8>>,
    replies: Receiver<u64>,
    pending: Option<Vec<u8>>,
    worker: Option<JoinHandle<File>>,
    completion: Arc<Completion>,
    // One indivisible reservation for the entire pool. Drop joins the worker
    // before releasing any fields. This must outlive the channels and pending.
    _credit: Permit,
}

impl Writer {
    pub(super) fn start(file: &File) -> io::Result<Self> {
        let credit = credits::try_acquire(Stage::Write, CAPACITY).ok_or_else(|| io::Error::other("write credits unavailable"))?;
        Self::spawn(file.try_clone()?, credit)
    }

    #[cfg(test)]
    pub(super) fn for_test(file: &File, pool: &'static credits::Pool) -> io::Result<Self> {
        let credit = pool.acquire(&[(Stage::Write, CAPACITY)], usize::MAX).ok_or_else(|| io::Error::other("write credits unavailable"))?;
        Self::spawn(file.try_clone()?, credit)
    }

    fn spawn(mut file: File, credit: Permit) -> io::Result<Self> {
        let position = Some(file.stream_position()?);
        let (recycle, free) = sync_channel(BLOCKS);
        for _ in 0..BLOCKS {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(BLOCK).map_err(io::Error::other)?;
            if bytes.capacity() > BLOCK {
                return Err(io::Error::other("output buffer exceeds reservation"));
            }
            recycle.send(bytes).map_err(|_| io::Error::other("output buffer pool closed"))?;
        }
        let (commands, queue) = sync_channel(BLOCKS);
        // Only one fence can be outstanding. Replies and recycled blocks
        // always fit, even if the producer unwinds before receiving them.
        let (reply, replies) = sync_channel(1);
        let completion = Arc::new(Completion::default());
        let status = Arc::clone(&completion);
        let worker = thread::Builder::new().name("export-write".into()).spawn(move || {
            // Record the failure before disconnecting any channel.
            if let Err(e) = drain(&mut file, &queue, &recycle, &reply) {
                let _ = status.error.set(e);
            }
            file
        })?;
        Ok(Self {
            sparse_append: false,
            position,
            commands: Some(commands),
            free,
            replies,
            pending: None,
            worker: Some(worker),
            completion,
            _credit: credit,
        })
    }

    pub(super) fn completion(&self) -> Arc<Completion> {
        Arc::clone(&self.completion)
    }

    fn send(&self, command: Command) -> io::Result<()> {
        let tx = self.commands.as_ref().ok_or_else(|| self.completion.failure())?;
        tx.send(command).map_err(|_| self.completion.failure())
    }

    fn submit(&mut self) -> io::Result<()> {
        if let Some(block) = self.pending.take() {
            self.send(Command::Data(block))?;
        }
        Ok(())
    }

    fn fence(&mut self, command: Command) -> io::Result<u64> {
        self.submit()?;
        self.send(command)?;
        self.replies.recv().map_err(|_| self.completion.failure())
    }

    fn join(&mut self) -> io::Result<File> {
        drop(self.commands.take());
        let worker = self.worker.take().ok_or_else(|| self.completion.failure())?;
        worker.join().map_err(|_| self.completion.failure())
    }

    pub(super) fn finish(mut self) -> io::Result<u64> {
        self.flush()?;
        let file = self.join()?;
        self.completion.finish(file)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // On cancellation discard the partial block. Never leave queued writes
        // running against a file being cleaned up or a shared journal offset.
        if self.worker.is_some() {
            let _ = self.join();
        }
    }
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.completion.error.get().is_some() {
            return Err(self.completion.failure());
        }
        if bytes.is_empty() {
            return Ok(0);
        }
        let bytes = if self.sparse_append {
            let capacity = BLOCK - self.pending.as_ref().map_or(0, Vec::len);
            match leading_run(bytes, capacity) {
                Run::Hole(n) => {
                    // Queue after the header and any preceding dense bytes.
                    // The worker alone moves the file cursor. No producer
                    // fence, payload allocation or credit is needed here.
                    self.submit()?;
                    self.send(Command::Hole(n))?;
                    self.position = self.position.and_then(|at| at.checked_add(n as u64));
                    return Ok(n);
                }
                Run::Data(n) => &bytes[..n],
            }
        } else {
            bytes
        };
        let block = match &mut self.pending {
            Some(block) => block,
            slot @ None => slot.insert(self.free.recv().map_err(|_| self.completion.failure())?),
        };
        let n = bytes.len().min(BLOCK - block.len());
        block.extend_from_slice(&bytes[..n]);
        if block.len() == BLOCK {
            self.submit()?;
        }
        self.position = self.position.and_then(|at| at.checked_add(n as u64));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.fence(Command::Flush).map(|_| ())
    }
}

impl Seek for Writer {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // Looking up a sample offset must not submit a short block or
        // wait for the disk. A latched error still poisons every query.
        if pos == SeekFrom::Current(0) {
            if let Some(at) = self.position {
                return self.completion.attempt(|| Ok(at));
            }
        } else {
            self.sparse_append = false;
        }
        let at = self.fence(Command::Seek(pos))?;
        self.position = Some(at);
        Ok(at)
    }
}

fn drain(file: &mut File, queue: &Receiver<Command>, free: &SyncSender<Vec<u8>>, reply: &SyncSender<u64>) -> io::Result<()> {
    for command in queue {
        match command {
            Command::Data(mut block) => {
                file.write_all(&block)?;
                block.clear();
                free.send(block).map_err(|_| io::Error::other("output buffer pool closed"))?;
            }
            Command::Hole(n) => {
                file.seek(SeekFrom::Current((n - 1) as i64))?;
                file.write_all(&[0])?;
            }
            Command::Flush => {
                file.flush()?;
                reply.send(0).map_err(io::Error::other)?;
            }
            Command::Seek(pos) => {
                file.flush()?;
                reply.send(file.seek(pos)?).map_err(io::Error::other)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_offsets_cover_partial_blocks_holes_and_failed_worker_seeks() {
        static POOL: credits::Pool = credits::Pool::new(usize::MAX);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"prefix").unwrap();
        let mut writer = Writer::for_test(&file, &POOL).unwrap();
        writer.sparse_append = true;
        writer.write_all(b"header").unwrap();
        assert_eq!(writer.stream_position().unwrap(), 12);
        assert_eq!(file.metadata().unwrap().len(), 6);
        let dense = vec![1; 2 * BLOCK];
        let accepted = writer.write(&dense).unwrap();
        assert!(accepted < dense.len());
        assert_eq!(writer.stream_position().unwrap(), 12 + accepted as u64);
        writer.write_all(&vec![0; BLOCK]).unwrap();
        let end = 12 + (accepted + BLOCK) as u64;
        assert_eq!(writer.stream_position().unwrap(), end);
        assert_eq!(writer.seek(SeekFrom::End(0)).unwrap(), end);
        writer.seek(SeekFrom::Start(6)).unwrap();
        writer.write_all(b"patch").unwrap();
        assert_eq!(writer.stream_position().unwrap(), 11);
        let failure = writer.seek(SeekFrom::Current(-100)).unwrap_err();
        assert_eq!(writer.stream_position().unwrap_err().kind(), failure.kind());
        assert!(writer.finish().is_err());
        assert_eq!(POOL.receipt().live, 0);
    }
}
