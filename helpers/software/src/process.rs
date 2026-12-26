use std::fs::File;
use std::io::{self, BufReader, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use crate::{DrainReceipt, I420, Packet, packets};

const WINDOW: u32 = 32;
const STALL: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(25);

struct Encoder(Child);

impl Drop for Encoder {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "software encode cancelled"));
    }
    Ok(())
}

fn check_status(status: ExitStatus) -> io::Result<()> {
    if !status.success() {
        return Err(io::Error::other(format!("encoder failed with {status}")));
    }
    Ok(())
}

fn poll(start: Instant, cancel: &AtomicBool) -> io::Result<()> {
    check_cancel(cancel)?;
    if start.elapsed() >= STALL {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "encoder stalled during input, output or drain"));
    }
    Ok(())
}

enum Event {
    Written,
    InputClosed,
    Packet(Packet),
    Eof,
}

type Events = SyncSender<io::Result<Event>>;

fn disconnected<T>(_: mpsc::SendError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "encoder worker disconnected")
}

fn write_frames(
    mut stdin: ChildStdin,
    frames: mpsc::Receiver<I420>,
    events: &Events,
) -> io::Result<Event> {
    for frame in frames {
        stdin.write_all(&frame.y)?;
        stdin.write_all(&frame.u)?;
        stdin.write_all(&frame.v)?;
        drop(frame);
        events.send(Ok(Event::Written)).map_err(disconnected)?;
    }
    drop(stdin);
    Ok(Event::InputClosed)
}

pub(super) fn stream(
    binary: &File,
    receipt: &mut DrainReceipt,
    cancel: &AtomicBool,
    mut source: impl FnMut(u32) -> io::Result<I420>,
    mut consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<()> {
    let request = receipt.requested;
    let mut child = Encoder(
        Command::new(format!("/proc/self/fd/{}", binary.as_raw_fd()))
            .args(&receipt.argv)
            .current_dir("/")
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let stdin = child.0.stdin.take().ok_or_else(|| io::Error::other("missing encoder stdin"))?;
    let stdout = child.0.stdout.take().ok_or_else(|| io::Error::other("missing encoder stdout"))?;
    let (input, frames) = mpsc::sync_channel(1);
    let (output, events) = mpsc::sync_channel(0);
    let writer = output.clone();
    let write = thread::Builder::new().spawn(move || {
        let result = write_frames(stdin, frames, &writer);
        let _ = writer.send(result);
    })?;
    let read = thread::Builder::new().spawn(move || {
        let result = packets::read(request, BufReader::new(stdout), |packet| {
            output.send(Ok(Event::Packet(packet))).map_err(disconnected)
        });
        let _ = output.send(result.map(|()| Event::Eof));
    })?;

    // A completed write frees the raw frame. Only a packet frees a picture
    // credit. Close stdin on the last submission even for a short stream.
    let mut input = Some(input);
    let mut writing = false;
    let mut sent = 0;
    let mut closed = false;
    let mut eof = false;
    while !closed || !eof {
        check_cancel(cancel)?;
        if !writing && sent < request.frames && sent - receipt.packets < WINDOW {
            let frame = source(sent)?;
            check_cancel(cancel)?;
            frame.validate(request, sent)?;
            let sender = input.as_ref().ok_or_else(|| io::Error::other("input closed early"))?;
            sender.send(frame).map_err(disconnected)?;
            writing = true;
            sent += 1;
            receipt.peak_outstanding = receipt.peak_outstanding.max(sent - receipt.packets);
            if sent == request.frames {
                drop(input.take());
            }
        }

        let start = Instant::now();
        let event = loop {
            poll(start, cancel)?;
            if let Some(status) = child.0.try_wait()? {
                check_status(status)?;
            }
            match events.recv_timeout(POLL) {
                Ok(result) => break result?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("encoder workers stopped early")),
            }
        };
        match event {
            Event::Written => writing = false,
            Event::InputClosed => closed = true,
            Event::Packet(packet) => {
                if packet.index != receipt.packets || receipt.packets >= sent {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "unsolicited or out-of-order packet"));
                }
                check_cancel(cancel)?;
                receipt.payload_bytes += packet.bytes.len() as u64;
                consume(packet)?;
                receipt.packets += 1;
            }
            Event::Eof => {
                if receipt.packets != request.frames {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete encoder output"));
                }
                eof = true;
            }
        }
    }

    // Terminal events are the last operations on each worker. On early
    // return the channels close and the guard kills and reaps the child.
    write.join().map_err(|_| io::Error::other("encoder writer panicked"))?;
    read.join().map_err(|_| io::Error::other("encoder reader panicked"))?;
    let start = Instant::now();
    loop {
        poll(start, cancel)?;
        if let Some(status) = child.0.try_wait()? {
            return check_status(status);
        }
        thread::sleep(POLL);
    }
}
