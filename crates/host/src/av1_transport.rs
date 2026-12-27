//! Explicit, one-shot transport for an installed software AV1 helper. No export path calls this.
//! Only protocol metadata is checked. Callers must validate the actual AV1 before publication.

use std::fs::File;
use std::io::{self, BufRead, BufReader, IoSlice, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use effectcraft_engine::raster::yuv::Frame420;
use effectcraft_export::encoder_helper::session::Session;
use effectcraft_export::encoder_helper::{Message, Mp4Request};
use effectcraft_helper_host::frames::Exchange;

const POLL: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(30);

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

// Outside the effectcraft-helper-* scan. No program, arguments or search path from project data.
fn installed(dir: &Path) -> io::Result<PathBuf> {
    let helpers = dir.join("helpers");
    let program = helpers.join(format!("effectcraft-av1-encoder{}", std::env::consts::EXE_SUFFIX));
    if !dir.is_absolute() || helpers.is_symlink() || program.is_symlink() || !program.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no installed software AV1 helper"));
    }
    Ok(program)
}

fn active(abort: &AtomicBool) -> io::Result<()> {
    if abort.load(Ordering::Acquire) { Err(io::Error::new(io::ErrorKind::Interrupted, "AV1 transport cancelled")) } else { Ok(()) }
}

fn remaining(start: Instant, abort: &AtomicBool) -> io::Result<Duration> {
    active(abort)?;
    TIMEOUT.checked_sub(start.elapsed()).map(|d| d.min(POLL)).ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "AV1 helper stalled"))
}

// Arm immediately after spawn, before taking either pipe. Reap on setup errors,
// cancellation, callback failure and unwinding as well as protocol errors.
struct Process<'a>(&'a mut Child);

impl Process<'_> {
    fn running(&mut self) -> io::Result<()> {
        if let Some(status) = self.0.try_wait()? {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, format!("AV1 helper exited before Close with {status}")));
        }
        Ok(())
    }

    fn finish(&mut self, abort: &AtomicBool) -> io::Result<()> {
        let start = Instant::now();
        loop {
            let wait = remaining(start, abort)?;
            if let Some(status) = self.0.try_wait()? {
                if !status.success() {
                    return Err(io::Error::other(format!("AV1 helper exited with {status}")));
                }
                return active(abort);
            }
            thread::sleep(wait);
        }
    }
}

impl Drop for Process<'_> {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

type Picture = (i64, Frame420);

// A pending input can coexist with a packet while the worker waits for a slot
// echo. Keep at most one slot's payload, even for reused oversized vectors.
struct PendingPicture {
    pts: i64,
    planes: [Box<[u8]>; 3],
}

impl PendingPicture {
    fn new((pts, frame): Picture, (width, height): (u16, u16)) -> io::Result<Self> {
        let Frame420::Bits8(planes) = frame else { return Err(invalid("expected 8-bit AV1 planes")) };
        if !planes.fits(width.into(), height.into()) {
            return Err(invalid("wrong AV1 plane lengths"));
        }
        Ok(Self { pts, planes: [planes.y, planes.u, planes.v].map(Vec::into_boxed_slice) })
    }

    // The file is positioned at the reserved slot. A short write may end in
    // any plane, including on writers that only handle the first slice.
    fn write_planes(self, file: &mut impl Write, slot_bytes: usize, stop: &AtomicBool) -> io::Result<()> {
        let end = self.planes.iter().try_fold(0usize, |n, plane| n.checked_add(plane.len()));
        if end != Some(slot_bytes) {
            return Err(invalid("AV1 planes do not fill the reserved slot"));
        }
        let mut slices = self.planes.each_ref().map(|plane| IoSlice::new(plane));
        write_slices(file, &mut slices, stop)
    }
}

fn write_slices(out: &mut impl Write, mut pending: &mut [IoSlice<'_>], stop: &AtomicBool) -> io::Result<()> {
    while !pending.is_empty() {
        active(stop)?;
        match out.write_vectored(pending) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "short AV1 transport write")),
            Ok(n) => IoSlice::advance_slices(&mut pending, n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    // Never advertise a completed slot if shutdown began during the write.
    active(stop)
}

// Offer the length and body together without buffering across protocol turns.
// Even Open with a 128-byte backend name fits. Never stage a packet here.
fn send_control(out: &mut impl Write, message: Message, stop: &AtomicBool) -> io::Result<()> {
    if !matches!(message, Message::Open { .. } | Message::Frame { .. } | Message::Flush | Message::Close) {
        return Err(invalid("expected an AV1 host control"));
    }
    const CAPACITY: usize = 192;
    let mut bytes = [0; CAPACITY];
    let mut tail = &mut bytes[..];
    message.write_to(&mut tail)?;
    let used = CAPACITY - tail.len();
    write_slices(out, &mut [IoSlice::new(&bytes[..used])], stop)?;
    out.flush()
}

// Exactly one request at a time. Acknowledgement after the consumer returns prevents
// the worker allocating the next packet while the previous one is still in transit.
enum Event {
    Input { first: Option<Message>, size: (u16, u16), reply: SyncSender<Option<PendingPicture>> },
    Output(Message, SyncSender<()>),
    Done(io::Result<()>),
}

fn disconnected<T>(_: T) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "AV1 transport disconnected")
}

fn next_event(events: &Receiver<Event>, abort: &AtomicBool) -> io::Result<Event> {
    let start = Instant::now();
    loop {
        match events.recv_timeout(remaining(start, abort)?) {
            Ok(event) => {
                active(abort)?;
                return Ok(event);
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(e) => return Err(disconnected(e)),
        }
    }
}

/// Start one explicitly requested SVT-AV1 or libaom stream. Supply owned 8-bit
/// limited-range Y/U/V and PTS in the requested time base, starting at zero.
/// The iterator is pulled only after the consumer accepts Opened. Subsequent
/// callbacks own one Packet each. At the declared delay limit the consumer
/// receives the oldest packet before the next pull, including the EOF probe.
/// All output is provisional, even after Flush.
///
/// Setting `abort` interrupts pipe and exit waits. The iterator and consumer run
/// on this thread and must handle their own cancellation. Returning an error from
/// either stops the child. No retry, fallback, muxing or destination access.
pub fn run(
    request: Mp4Request,
    slots: u8,
    abort: &AtomicBool,
    frames: impl IntoIterator<Item = io::Result<(i64, Frame420)>>,
    mut consume: impl FnMut(Message) -> io::Result<()>,
) -> io::Result<()> {
    active(abort)?;
    let size = request.exchange_bytes(slots)?;
    let exe = std::env::current_exe()?;
    let program = installed(exe.parent().ok_or_else(|| invalid("missing executable directory"))?)?;
    let mut exchange = Exchange::create()?;
    let file = exchange.try_clone_file()?;
    file.set_len(size as u64)?;
    // Keep the producer alive until the pipes have been disconnected and the
    // child reaped. Dropping it may join a producer waiting for shutdown.
    let mut frames = frames.into_iter();
    active(abort)?;
    let mut child = Command::new(program)
        .arg("--effectcraft-av1-v2")
        .arg(exchange.path())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut process = Process(&mut child);
    let stdin = process.0.stdin.take().ok_or_else(|| invalid("missing AV1 helper stdin"))?;
    let stdout = process.0.stdout.take().ok_or_else(|| invalid("missing AV1 helper stdout"))?;
    let (tx, events) = sync_channel(1);
    // The worker may outlive run's join grace, so it cannot borrow abort.
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let worker = thread::Builder::new().name("av1-transport".into()).spawn(move || {
        let result = transfer(request, slots, file, stdout, stdin, &tx, &worker_stop);
        let _ = tx.send(Event::Done(result));
    })?;
    let result = pump(
        &events,
        abort,
        || process.running(),
        &mut frames,
        |message| {
            if matches!(message, Message::Opened(_)) {
                exchange.unlink();
            }
            consume(message)
        },
    );
    stop.store(true, Ordering::Release);
    drop(events);
    if let Err(error) = result {
        // Kill before joining a worker that may be blocked in either pipe. A
        // descendant holding a pipe open must not make cancellation wait forever.
        drop(process);
        let start = Instant::now();
        while !worker.is_finished() && start.elapsed() < Duration::from_millis(250) {
            thread::sleep(Duration::from_millis(1));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
        return Err(error);
    }
    worker.join().map_err(disconnected)?;
    process.finish(abort)
}

fn pump(
    events: &Receiver<Event>,
    abort: &AtomicBool,
    mut running: impl FnMut() -> io::Result<()>,
    frames: &mut impl Iterator<Item = io::Result<Picture>>,
    mut consume: impl FnMut(Message) -> io::Result<()>,
) -> io::Result<()> {
    // The worker cannot send Close while waiting for a callback. Even a
    // successful exit here is premature. Done, in contrast, may race exit.
    let mut ready = || {
        active(abort)?;
        running()
    };
    loop {
        match next_event(events, abort)? {
            Event::Input { first, size, reply } => {
                ready()?;
                if let Some(message) = first {
                    consume(message)?;
                    ready()?;
                }
                let frame = frames.next().transpose()?;
                active(abort)?;
                let frame = frame.map(|picture| PendingPicture::new(picture, size)).transpose()?;
                ready()?;
                reply.send(frame).map_err(disconnected)?;
            }
            Event::Output(message, reply) => {
                ready()?;
                consume(message)?;
                ready()?;
                reply.send(()).map_err(disconnected)?;
            }
            Event::Done(result) => return result,
        }
    }
}

fn deliver(events: &SyncSender<Event>, message: Message) -> io::Result<()> {
    let (tx, rx) = sync_channel(1);
    events.send(Event::Output(message, tx)).map_err(disconnected)?;
    rx.recv().map_err(disconnected)
}

#[derive(Clone, Copy, Default)]
struct Sent {
    open: bool,
    submitted: Option<i64>,
    flush: bool,
}

fn receive(input: &mut BufReader<Replies<'_, impl Read>>, session: &mut Session) -> io::Result<Message> {
    // A reply can straddle refills. The first byte tells us which requests
    // could have produced it. A later pull may already have reused a slot,
    // granted another packet credit or begun draining.
    let source = input.get_ref();
    let sent = if input.buffer().is_empty() { source.sent } else { source.buffered_at };
    let message = Message::read_from(input)?;
    match &message {
        Message::Opened(_) if !sent.open => return Err(invalid("AV1 receipt arrived before Open")),
        Message::Frame { pts, .. } | Message::Packet { pts, .. } if Some(*pts) > sent.submitted => {
            return Err(invalid("AV1 reply arrived before its picture was submitted"));
        }
        Message::Flush if !sent.flush => return Err(invalid("AV1 helper acknowledged Flush before the request")),
        _ => {}
    }
    session.receive(&message)?;
    Ok(message)
}

fn receive_progress(input: &mut BufReader<Replies<'_, impl Read>>, session: &mut Session, events: &SyncSender<Event>) -> io::Result<()> {
    if let packet @ Message::Packet { .. } = receive(input, session)? {
        deliver(events, packet)?;
    }
    Ok(())
}

// Check shutdown at pipe reads, not every field served by the buffer. A
// descendant may still be writing fragments after the direct child exits.
struct Replies<'a, R> {
    source: R,
    stop: &'a AtomicBool,
    sent: Sent,
    buffered_at: Sent,
}

impl<R: Read> Read for Replies<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // read_exact retries Interrupted, so shutdown needs a terminal error.
            if self.stop.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "AV1 transport stopped"));
            }
            match self.source.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Ok(n) => {
                    self.buffered_at = self.sent;
                    return Ok(n);
                }
                result => return result,
            }
        }
    }
}

fn transfer(
    request: Mp4Request,
    slots: u8,
    mut file: File,
    input: impl Read,
    mut output: impl Write,
    events: &SyncSender<Event>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut input = BufReader::new(Replies { source: input, stop, sent: Sent::default(), buffered_at: Sent::default() });
    let mut session = Session::default();
    receive(&mut input, &mut session)?;
    send_control(&mut output, session.open_requested(request, slots)?, stop)?;
    input.get_mut().sent.open = true;
    let opened = receive(&mut input, &mut session)?;
    let config = session.receipt().ok_or_else(|| invalid("missing software AV1 receipt"))?.config;
    // Opened and the next due packet each immediately precede an input pull.
    // One reply acknowledges delivery and supplies the picture (or EOF).
    let mut first = Some(opened);

    loop {
        let (tx, rx) = sync_channel(1);
        events.send(Event::Input { first: first.take(), size: (config.width, config.height), reply: tx }).map_err(disconnected)?;
        let Some(picture) = rx.recv().map_err(disconnected)? else { break };
        let pts = picture.pts;
        let slot = loop {
            if let Some(slot) = session.acquire(pts)? {
                break slot;
            }
            // Only wait for a free slot once we know there is another picture.
            receive_progress(&mut input, &mut session, events)?;
        };
        let range = session.ring()?.writable_range(slot, pts)?;
        file.seek(SeekFrom::Start(range.start as u64))?;
        picture.write_planes(&mut file, range.len(), stop)?;
        send_control(&mut output, session.submit(slot, pts)?, stop)?;
        input.get_mut().sent.submitted = Some(pts);

        // A submission can put us at most one packet beyond the declared
        // delay. Slot echoes do not restore that credit. Leave short tails
        // for Flush and never request another input while draining.
        while session.packet_due() {
            if let packet @ Message::Packet { .. } = receive(&mut input, &mut session)? {
                first = Some(packet);
                break;
            }
        }
    }

    send_control(&mut output, session.flush()?, stop)?;
    input.get_mut().sent.flush = true;
    loop {
        match receive(&mut input, &mut session)? {
            Message::Flush => break,
            packet @ Message::Packet { .. } => deliver(events, packet)?,
            _ => {}
        }
    }
    send_control(&mut output, session.close()?, stop)?;
    drop(output);
    if !input.fill_buf()?.is_empty() {
        return Err(invalid("unexpected AV1 output after Flush"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
