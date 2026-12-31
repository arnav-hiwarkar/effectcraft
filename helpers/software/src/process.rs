use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use crate::{DrainReceipt, InputPicture, Packet, Request, packets};

mod grain;
mod svt;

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

enum Event<F> {
    Written(F),
    InputClosed,
    Packet(Packet, u32),
    Eof,
}

type Events<F> = SyncSender<io::Result<Event<F>>>;

fn disconnected<T>(_: mpsc::SendError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "encoder worker disconnected")
}

fn write_picture(out: &mut impl Write, frame: &impl InputPicture, request: Request, index: u32, started: &AtomicU32) -> io::Result<()> {
    // Validate the exact slices being written, even for an external owner.
    let view = frame.view()?;
    view.validate(request, index)?;
    if matches!(request.provider, crate::Provider::SvtAv1Tier { color, .. } if color != crate::SvtColor::Rec709)
        && view.planes.iter().any(|plane| plane.as_chunks::<2>().0.iter().any(|word| word[1] > 3))
    {
        return Err(crate::invalid("expected low-aligned ten-bit SVT samples"));
    }

    // A packet may arrive before write_all returns. A frame still being
    // filled or parked in the channel never grants output credit.
    started.fetch_add(1, Ordering::Release);
    for plane in view.planes {
        out.write_all(plane)?;
    }
    Ok(())
}

fn write_frames<F: InputPicture>(
    mut stdin: impl Write,
    frames: mpsc::Receiver<F>,
    events: &Events<F>,
    started: &AtomicU32,
    request: Request,
) -> io::Result<Event<F>> {
    for (index, frame) in (0..).zip(frames) {
        write_picture(&mut stdin, &frame, request, index, started)?;
        events.send(Ok(Event::Written(frame))).map_err(disconnected)?;
    }
    drop(stdin);
    Ok(Event::InputClosed)
}

pub(super) fn stream<F: InputPicture>(
    binary: &File,
    receipt: &mut DrainReceipt,
    cancel: &AtomicBool,
    free: VecDeque<F>,
    fill: impl FnMut(u32, &mut F) -> io::Result<()>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<()> {
    let request = receipt.requested;
    // Keep the descriptor alive until the child has exited, including on
    // cancellation. The trial and live encoder get independent tables.
    let _table = grain::attach(receipt)?;
    let offline = request.offline_svt();
    let mut child = Encoder(
        Command::new(format!("/proc/self/fd/{}", binary.as_raw_fd()))
            .args(&receipt.argv)
            .current_dir("/")
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if offline.is_some() { Stdio::piped() } else { Stdio::null() })
            .spawn()?,
    );
    let stdin = child.0.stdin.take().ok_or_else(|| io::Error::other("missing encoder stdin"))?;
    let stdout = child.0.stdout.take().ok_or_else(|| io::Error::other("missing encoder stdout"))?;
    let started = AtomicU32::new(0);
    thread::scope(|scope| {
        // Drop the process guard *inside* the scope. On any error, close
        // channels and kill the child before waiting for blocked pipe I/O.
        let mut child = child;
        let settings = if let Some((preset, crf)) = offline {
            let stderr = child.0.stderr.take().ok_or_else(|| io::Error::other("missing SVT settings stream"))?;
            let tiered = matches!(request.provider, crate::Provider::SvtAv1Tier { .. });
            Some(thread::Builder::new().spawn_scoped(scope, move || svt::read(stderr, preset, crf, tiered))?)
        } else {
            None
        };
        let (input, frames) = mpsc::sync_channel(1);
        let (output, events) = mpsc::sync_channel(0);
        let writer = output.clone();
        let started = &started;
        let write = thread::Builder::new().spawn_scoped(scope, move || {
            let result = write_frames(stdin, frames, &writer, started, request);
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
        result?;
        if let Some(worker) = settings {
            receipt.reported_settings = Some(worker.join().map_err(|_| io::Error::other("SVT settings reader panicked"))??);
        }
        Ok(())
    })
}

fn pump<F: InputPicture>(
    input: SyncSender<F>,
    mut receive: impl FnMut() -> io::Result<Event<F>>,
    receipt: &mut DrainReceipt,
    cancel: &AtomicBool,
    mut free: VecDeque<F>,
    mut fill: impl FnMut(u32, &mut F) -> io::Result<()>,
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
            frame.view()?.validate(request, sent)?;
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
            if request.offline_svt().is_some() && receipt.peak_outstanding >= WINDOW {
                return Err(io::Error::other("offline SVT reached the 32-picture pipe window"));
            }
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
                receipt.input_bytes += request.plane_bytes().into_iter().sum::<usize>() as u64;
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

fn next_event<F>(events: &mpsc::Receiver<io::Result<Event<F>>>, child: &mut Child, cancel: &AtomicBool) -> io::Result<Event<F>> {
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
