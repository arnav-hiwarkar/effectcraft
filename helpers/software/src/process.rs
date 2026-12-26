use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use crate::{DrainReceipt, I420, Packet, packets};

mod grain;

pub(super) const WINDOW: u32 = 32;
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
    Written(I420),
    InputClosed,
    Packet(Packet, u32),
    Eof,
}

type Events = SyncSender<io::Result<Event>>;

fn disconnected<T>(_: mpsc::SendError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "encoder worker disconnected")
}

fn write_frames(mut stdin: ChildStdin, frames: mpsc::Receiver<I420>, events: &Events, started: &AtomicU32) -> io::Result<Event> {
    for frame in frames {
        // A packet may arrive before write_all returns, but a frame parked
        // in the channel or still being filled never grants output credit.
        started.fetch_add(1, Ordering::Release);
        stdin.write_all(&frame.y)?;
        stdin.write_all(&frame.u)?;
        stdin.write_all(&frame.v)?;
        events.send(Ok(Event::Written(frame))).map_err(disconnected)?;
    }
    drop(stdin);
    Ok(Event::InputClosed)
}

pub(super) fn stream(
    binary: &File,
    receipt: &mut DrainReceipt,
    cancel: &AtomicBool,
    free: VecDeque<I420>,
    fill: impl FnMut(u32, &mut I420) -> io::Result<()>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<()> {
    let request = receipt.requested;
    // Keep the descriptor alive until the child has exited, including on
    // cancellation. The trial and live encoder get independent tables.
    let _table = grain::attach(receipt)?;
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
    let started = AtomicU32::new(0);
    thread::scope(|scope| {
        // Drop the process guard *inside* the scope. On any error, close
        // channels and kill the child before waiting for blocked pipe I/O.
        let mut child = child;
        let (input, frames) = mpsc::sync_channel(1);
        let (output, events) = mpsc::sync_channel(0);
        let writer = output.clone();
        let started = &started;
        let write = thread::Builder::new().spawn_scoped(scope, move || {
            let result = write_frames(stdin, frames, &writer, started);
            let _ = writer.send(result);
        })?;
        let read = thread::Builder::new().spawn_scoped(scope, move || {
            let result = packets::read(request, BufReader::new(stdout), |packet| {
                let count = started.load(Ordering::Acquire);
                output.send(Ok(Event::Packet(packet, count))).map_err(disconnected)
            });
            let _ = output.send(result.map(|()| Event::Eof));
        })?;

        let result = pump(input, || next_event(&events, &mut child.0, cancel), receipt, cancel, free, fill, consume);
        drop(events);
        let result = result.and_then(|()| wait_for_exit(&mut child.0, cancel));
        drop(child);
        let written = write.join();
        let parsed = read.join();
        written.map_err(|_| io::Error::other("encoder writer panicked"))?;
        parsed.map_err(|_| io::Error::other("encoder reader panicked"))?;
        result
    })
}

fn pump(
    input: SyncSender<I420>,
    mut receive: impl FnMut() -> io::Result<Event>,
    receipt: &mut DrainReceipt,
    cancel: &AtomicBool,
    mut free: VecDeque<I420>,
    mut fill: impl FnMut(u32, &mut I420) -> io::Result<()>,
    mut consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<()> {
    let request = receipt.requested;
    let mut input = Some(input);
    let mut prepared = None;
    let mut sent = 0;
    let mut closed = false;
    let mut eof = false;
    while !closed || !eof {
        check_cancel(cancel)?;
        // Reserve a picture credit even for the one speculative fill.
        // Only an accepted packet restores it, regardless of slot reuse.
        if prepared.is_none()
            && sent < request.frames
            && sent - receipt.packets < WINDOW
            && let Some(mut frame) = free.pop_front()
        {
            fill(sent, &mut frame)?;
            check_cancel(cancel)?;
            frame.validate(request, sent)?;
            prepared = Some(frame);
        }

        // At most one dispatch per writer credit. Never block the only
        // receiver of Written and Packet on an input channel send.
        if sent == receipt.frames_written
            && let Some(frame) = prepared.take()
        {
            let sender = input.as_ref().ok_or_else(|| io::Error::other("input closed early"))?;
            sender.try_send(frame).map_err(|error| match error {
                mpsc::TrySendError::Full(_) => io::Error::other("writer credit lost"),
                mpsc::TrySendError::Disconnected(_) => io::Error::new(io::ErrorKind::BrokenPipe, "encoder writer stopped"),
            })?;
            sent += 1;
            receipt.peak_outstanding = receipt.peak_outstanding.max(sent - receipt.packets);
            if let Some(ring) = &mut receipt.ring
                && sent as usize > ring.slots
            {
                ring.reuses += 1;
            }
            if sent == request.frames {
                drop(input.take());
            }
            // With a second slot this overlaps the next fill with I/O.
            continue;
        }

        match receive()? {
            Event::Written(frame) => {
                receipt.frames_written += 1;
                receipt.input_bytes += (frame.y.len() + frame.u.len() + frame.v.len()) as u64;
                // Only the completed pipe write returns ownership. The
                // picture window still advances exclusively on packets.
                if sent < request.frames {
                    free.push_back(frame);
                }
            }
            Event::InputClosed => {
                if receipt.frames_written != request.frames {
                    return Err(io::Error::other("encoder input closed early"));
                }
                closed = true;
            }
            Event::Packet(packet, started) => {
                if packet.index != receipt.packets || packet.index >= started {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "unsolicited or out-of-order packet"));
                }
                check_cancel(cancel)?;
                if packet.index == 0 {
                    receipt.starts_at_first_packet = started;
                }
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

    Ok(())
}

fn wait_for_exit(child: &mut Child, cancel: &AtomicBool) -> io::Result<()> {
    let start = Instant::now();
    // EOF can precede exit by a small fraction of a poll. This race
    // occurs independently for the trial and the movie. Back off for a
    // child that really does have more work after closing stdout.
    let mut delay = Duration::from_micros(100);
    loop {
        poll(start, cancel)?;
        if let Some(status) = child.try_wait()? {
            return check_status(status);
        }
        thread::sleep(delay);
        delay = (delay * 2).min(POLL);
    }
}

fn next_event(events: &mpsc::Receiver<io::Result<Event>>, child: &mut Child, cancel: &AtomicBool) -> io::Result<Event> {
    let start = Instant::now();
    loop {
        poll(start, cancel)?;
        if let Some(status) = child.try_wait()? {
            check_status(status)?;
        }
        match events.recv_timeout(POLL) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("encoder workers stopped early"));
            }
        }
    }
}

#[cfg(test)]
mod tests;
