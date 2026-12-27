//! Linux SVT1 and FAV1 sidecars. Only command words and compressed packets cross the
//! socket. File descriptor 0 gives the child a read-only view of the slots.

mod fragment;
mod hold;
mod ring;

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use effectcraft_export::{ExportError, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, av1_sample_is_key};
use effectcraft_software::{Install, Request, pinned_ffmpeg_sidecar, pinned_svt_sidecar};

use super::{POLL, digest, hex};
use ring::Ring;

const STALL: Duration = Duration::from_secs(30);
const MAX_PACKET: usize = 16 << 20;
const SVT_READ_AHEAD: usize = 16 << 10;

fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

// A temporal delimiter is on the wire only. Reject an impossible length
// immediately. If the difference could be the delimiter, inspect just its
// two bytes before allocating any of the group's remaining payload budget.
fn check_wire_len(len: usize, room: usize) -> io::Result<()> {
    if room == 0 || !(2..=MAX_PACKET).contains(&len) || len > room.saturating_add(2) {
        return Err(bad("invalid or over-budget SVT packet length"));
    }
    Ok(())
}

fn start_packet(len: usize, first: [u8; 2], room: usize) -> io::Result<(Vec<u8>, usize)> {
    if first == [0x12, 0] {
        if len == 2 {
            return Err(bad("empty SVT packet"));
        }
        return Ok((vec![0; len - 2], 0));
    }
    if len > room {
        return Err(bad("SVT packet exceeds remaining seed budget"));
    }
    let mut bytes = vec![0; len];
    bytes[..2].copy_from_slice(&first);
    Ok((bytes, 2))
}

#[derive(Clone, Copy)]
pub(super) enum Preset {
    P4 = 4,
    P6 = 6,
    P8 = 8,
    P10 = 10,
    P8Hold,
    P8Card,
    Ffmpeg,
    FfmpegHold,
}

impl Preset {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "ffmpeg-shm-rt8" => Some(Self::Ffmpeg),
            "ffmpeg-shm-rt8-hold" => Some(Self::FfmpegHold),
            "svt-shm-p4" => Some(Self::P4),
            "svt-shm-p6" => Some(Self::P6),
            "svt-shm-p8" => Some(Self::P8),
            "svt-shm-p8-hold" => Some(Self::P8Hold),
            "svt-shm-p8-card" => Some(Self::P8Card),
            "svt-shm-p10" => Some(Self::P10),
            _ => None,
        }
    }

    pub(super) fn static_delivery(self) -> bool {
        matches!(self, Self::P8Hold | Self::P8Card | Self::FfmpegHold)
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

// A poll timeout says nothing about the unsent suffix. Keep the original
// deadline, and record progress even if the rest of this message fails.
fn write_message(
    mut bytes: &[u8],
    mut check: impl FnMut() -> io::Result<()>,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    started: &mut bool,
) -> io::Result<()> {
    while !bytes.is_empty() {
        check()?;
        match write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                *started = true;
                bytes = &bytes[n..];
            }
            Err(e) if retryable(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct Peer<'a> {
    child: Child,
    wire: BufReader<UnixStream>,
    stop: Option<&'a AtomicBool>,
}

impl Drop for Peer<'_> {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl<'a> Peer<'a> {
    fn start(binary: File, ring: &Ring, stop: Option<&'a AtomicBool>, ffmpeg: bool) -> io::Result<Self> {
        let slots = File::open(format!("/proc/self/fd/{}", ring.file.as_raw_fd()))?;
        let (wire, sidecar) = UnixStream::pair()?;
        wire.set_read_timeout(Some(POLL))?;
        wire.set_write_timeout(Some(POLL))?;
        let child = Command::new(format!("/proc/self/fd/{}", binary.as_raw_fd()))
            .current_dir("/")
            .env_clear()
            .stdin(slots)
            .stdout(Stdio::from(OwnedFd::from(sidecar)))
            .stderr(Stdio::null())
            .spawn()?;
        // Capacity zero preserves direct FAV1 reads. All reads, including
        // the EOF check after END, must use this same reader.
        let wire = BufReader::with_capacity(if ffmpeg { 0 } else { SVT_READ_AHEAD }, wire);
        Ok(Self { child, wire, stop })
    }

    fn check(&self, by: Instant) -> io::Result<()> {
        if self.stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= by {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    // Preserve partial reads across poll timeouts. Even a trickle of bytes
    // cannot extend the absolute deadline for a complete message.
    fn read(&mut self, buf: &mut [u8], by: Instant) -> io::Result<usize> {
        loop {
            self.check(by)?;
            match self.wire.read(buf) {
                Err(e) if retryable(&e) => {}
                result => return result,
            }
        }
    }

    fn write(&self, bytes: &[u8], by: Instant, started: &mut bool) -> io::Result<()> {
        write_message(bytes, || self.check(by), |part| self.wire.get_ref().write(part), started)
    }

    fn exact(&mut self, mut buf: &mut [u8], by: Instant) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.read(buf, by)?;
            if n == 0 {
                return Err(bad("AV1 helper closed its socket early"));
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    fn word(&mut self, by: Instant) -> io::Result<u32> {
        let mut bytes = [0; 4];
        self.exact(&mut bytes, by)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn payload(&mut self, max: usize, by: Instant) -> io::Result<Vec<u8>> {
        let len = self.word(by)? as usize;
        if !(1..=max).contains(&len) {
            return Err(bad("invalid AV1 payload length"));
        }
        // Skip the delimiter before copying a large packet. A split prefix
        // (or an unbuffered peer) still needs the ordinary post-read strip.
        let stripped = len >= 2 && self.wire.buffer().starts_with(&[0x12, 0]);
        if stripped {
            self.wire.consume(2);
        }
        let mut bytes = vec![0; if stripped { len - 2 } else { len }];
        self.exact(&mut bytes, by)?;
        if !stripped && bytes.starts_with(&[0x12, 0]) {
            bytes.drain(..2);
        }
        Ok(bytes)
    }

    fn seed_payload(&mut self, room: usize, by: Instant) -> io::Result<Vec<u8>> {
        let len = self.word(by)? as usize;
        check_wire_len(len, room)?;
        let mut first = [0; 2];
        self.exact(&mut first, by)?;
        let (mut data, used) = start_packet(len, first, room)?;
        self.exact(&mut data[used..], by)?;
        Ok(data)
    }

    // Whole events already in read-ahead need no change to the socket
    // mode. A split SVT1 event is continued separately, without waiting.
    fn buffered_event(&self) -> bool {
        let Some((header, rest)) = self.wire.buffer().split_first_chunk::<8>() else { return false };
        if header[..4] != 1u32.to_le_bytes() {
            return header[..4] != 2u32.to_le_bytes(); // END belongs to finish.
        }
        let Some((size, payload)) = rest.split_first_chunk::<4>() else { return false };
        let len = u32::from_le_bytes(*size) as usize;
        len > MAX_PACKET || payload.len() >= len
    }

    fn end(&mut self, by: Instant) -> io::Result<()> {
        if self.read(&mut [0], by)? != 0 {
            return Err(bad("trailing AV1 output"));
        }
        loop {
            self.check(by)?;
            if let Some(status) = self.child.try_wait()? {
                return if status.success() { Ok(()) } else { Err(bad("AV1 helper failed at exit")) };
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

pub(super) fn open<'a>(
    preset: Preset,
    install: Install<'_>,
    request: Request,
    r: &HardwareRequest,
    by: Instant,
    stop: Option<&'a AtomicBool>,
    earlier: &str,
) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
    let ffmpeg = matches!(preset, Preset::Ffmpeg | Preset::FfmpegHold);
    let route = if ffmpeg { "FFmpeg" } else { "SVT" };
    let declined = |e: io::Error| HardwareRefusal::Declined(format!("{route} shared input failed to open: {e}"));
    let hold = preset.static_delivery().then(|| hold::Plan::reserve(request)).transpose()?;
    let frames = if hold.is_some() { request.keyint } else { request.frames };
    let number = if ffmpeg || hold.is_some() { Preset::P8 as u32 } else { preset as u32 };
    let binary = if ffmpeg { pinned_ffmpeg_sidecar(&install, digest) } else { pinned_svt_sidecar(&install, digest) }.map_err(declined)?;
    let ring = Ring::new(request.width, request.height, frames).map_err(declined)?;
    let mut peer = Peer::start(binary, &ring, stop, ffmpeg).map_err(declined)?;
    // SVT 4's level of parallelism is a level, not a thread count.
    let level = if ffmpeg {
        request.threads
    } else if request.threads >= 8 && request.width >= 1920 {
        2
    } else {
        1
    };
    let words = [
        u32::from_le_bytes(if ffmpeg { *b"FAV1" } else { *b"SVT1" }),
        number,
        request.width,
        request.height,
        request.fps_num,
        request.fps_den,
        frames,
        request.target_kbps,
        request.keyint,
        level,
    ];
    let hello = words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    // Only live picture commands count towards dispatch.
    peer.write(&hello, by, &mut false).map_err(declined)?;
    let mut accepted = [0; 40];
    peer.exact(&mut accepted, by).map_err(declined)?;
    if accepted.as_slice() != hello.as_slice() {
        return Err(declined(bad("AV1 open receipt mismatch")));
    }
    // Older sidecars returned the provisional sequence OBU alone. It can
    // differ from in-band headers. Decline before accepting real pictures.
    let probe = peer.payload(if ffmpeg { 65536 } else { 4096 }, by).map_err(declined)?;
    let sample = probe.as_slice();
    if !av1_sample_is_key(sample).map_err(HardwareRefusal::Declined)? {
        return Err(declined(bad("expected an AV1 probe key frame")));
    }
    let (config, _) = r.av1_trial(std::iter::once(sample), false, None).map_err(HardwareRefusal::Declined)?;
    let suffix = match preset {
        Preset::P8Hold | Preset::FfmpegHold => "-hold",
        Preset::P8Card => "-card",
        _ => "",
    };
    let description = if ffmpeg {
        format!(
            "FFmpeg libaom shared input (experimental, one probe frame), ffmpeg-shm-rt8{suffix}@sha256:{}, {level} threads, {} kbps CBR requested{earlier}",
            hex(&install.expected_sha256),
            request.target_kbps,
        )
    } else {
        format!(
            "SVT-AV1 4.0.0 shared input (experimental, one probe frame), svt-shm-p{number}{suffix}@sha256:{}, parallelism {level}, {} kbps CBR requested{earlier}",
            hex(&install.expected_sha256),
            request.target_kbps,
        )
    };
    let job = Job {
        peer,
        ring,
        ffmpeg,
        config,
        description,
        den: i64::from(request.fps_den),
        ready: Vec::new(),
        fragment: None,
        seed_room: None,
        dispatched: false,
        ended: false,
    };
    if let Some(plan) = hold {
        return Ok(Box::new(plan.start(job)));
    }
    Ok(Box::new(job))
}

struct Job<'a> {
    peer: Peer<'a>,
    ring: Ring,
    ffmpeg: bool,
    config: Vec<u8>,
    description: String,
    den: i64,
    ready: Vec<HardwarePacket>,
    fragment: Option<fragment::Fragment>,
    // Budget at the start of this receive batch, before Hold::capture.
    seed_room: Option<usize>,
    dispatched: bool,
    ended: bool,
}

impl Job<'_> {
    fn packet_room(&self) -> Option<usize> {
        if self.ffmpeg {
            return None;
        }
        // At most WINDOW earlier packets await the authoritative group debit.
        self.seed_room.map(|room| room.saturating_sub(self.ready.iter().map(|p| p.data.len()).sum::<usize>()))
    }

    fn event(&mut self, draining: bool) -> io::Result<()> {
        let mut split = self.fragment.take();
        let (by, kind, index) = if let Some(reply) = &mut split {
            reply.complete(&mut self.peer, &self.ring)?;
            let (kind, index) = reply.header();
            (reply.by, kind, index)
        } else {
            let by = Instant::now() + STALL;
            (by, self.peer.word(by)?, self.peer.word(by)?)
        };
        match kind {
            0 => self.ring.release(index)?,
            1 => {
                if self.ready.len() >= ring::WINDOW as usize {
                    return Err(bad("AV1 packets were not collected"));
                }
                self.ring.packet(index)?;
                let data = match (split, self.packet_room()) {
                    (Some(reply), _) => reply.payload(),
                    (None, Some(room)) => self.peer.seed_payload(room, by)?,
                    (None, None) => self.peer.payload(MAX_PACKET, by)?,
                };
                let key = av1_sample_is_key(&data).map_err(io::Error::other)?;
                let pts = i64::from(index) * self.den;
                self.ready.push(HardwarePacket { data, pts, dts: pts, key });
            }
            2 if draining && self.ring.drained(index) => {
                self.peer.end(by)?;
                self.ended = true;
            }
            _ => return Err(bad("invalid AV1 message or premature end")),
        }
        Ok(())
    }

    fn collect_svt(&mut self) -> io::Result<()> {
        let mut budget = fragment::POLL_BYTES;
        let by = Instant::now() + STALL;
        self.peer.check(by)?;
        // Never start a fresh socket wait. Continue only a reply whose
        // prefix has already arrived. Leave END, EOF and exit to finish.
        while self.ready.len() < ring::WINDOW as usize {
            if self.fragment.is_some() || !self.peer.buffered_event() {
                if self.fragment.is_none() && (self.peer.wire.buffer().is_empty() || self.ring.awaiting_end()) {
                    break;
                }
                let room = self.packet_room().unwrap_or(MAX_PACKET);
                let reply = self.fragment.get_or_insert_with(|| fragment::Fragment::new(&self.ring, room));
                if !reply.poll(&mut self.peer, &self.ring, &mut budget)? {
                    break;
                }
            }
            self.event(false)?;
        }
        self.peer.check(by)
    }

    fn failure(&mut self, error: io::Error) -> ExportError {
        self.ended = true;
        let _ = self.peer.child.kill();
        if self.peer.stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            ExportError::Cancelled
        } else {
            ExportError::Encode(format!("AV1 shared input failed: {error}"))
        }
    }

    fn active(&self) -> Result<(), ExportError> {
        if self.ended { Err(ExportError::Encode("AV1 stream ended".into())) } else { Ok(()) }
    }

    // Full, sparse and retained submissions share backpressure, cancellation,
    // ordinal submission and drain. A failed command poisons the entire job.
    fn send(&mut self, ranges: [(usize, usize); 3], prepare: impl FnOnce(&mut Ring) -> io::Result<u32>) -> Result<(), ExportError> {
        self.active()?;
        while self.ring.full() {
            self.event(false).map_err(|e| self.failure(e))?;
        }
        let by = self.fragment.as_ref().map_or_else(|| Instant::now() + STALL, |reply| reply.by);
        self.peer.check(by).map_err(|e| self.failure(e))?;
        let index = prepare(&mut self.ring).map_err(|e| self.failure(e))?;
        // SVT1 still receives exactly one ordinal. Only FAV1 gets the
        // validated changes relative to the released n-2 generation.
        let mut command = [0; 28];
        command[..4].copy_from_slice(&index.to_le_bytes());
        if self.ffmpeg {
            for (chunk, (start, len)) in command[4..].chunks_exact_mut(8).zip(ranges) {
                chunk[..4].copy_from_slice(&(start as u32).to_le_bytes());
                chunk[4..].copy_from_slice(&(len as u32).to_le_bytes());
            }
        }
        let len = if self.ffmpeg { 28 } else { 4 };
        self.peer.write(&command[..len], by, &mut self.dispatched).map_err(|e| self.failure(e))
    }
}

impl HardwareJob for Job<'_> {
    fn description(&self) -> String {
        self.description.clone()
    }
    fn on_hardware(&self) -> bool {
        false
    }
    fn no_input_dispatched(&self) -> bool {
        // Both SVT1 and FAV1 require an ordinal before importing a
        // live slot. Even one written command byte closes fallback.
        !self.dispatched
    }
    fn codec_config(&self) -> &[u8] {
        &self.config
    }
    fn reorder(&self) -> u32 {
        0
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<(), ExportError> {
        self.send([(0, y.len()), (0, u.len()), (0, v.len())], |ring| ring.write(y, u, v))
    }
    fn retains_planar_pair(&self) -> bool {
        true
    }
    fn repeat_planar(&mut self, source: u64) -> Result<bool, ExportError> {
        self.send([(0, 0); 3], |ring| ring.reuse(source))?;
        Ok(true)
    }
    fn patch_planar(&mut self, source: u64, changes: [(usize, &[u8]); 3]) -> Result<bool, ExportError> {
        self.send(changes.map(|(start, bytes)| (start, bytes.len())), |ring| ring.patch(source, changes))?;
        Ok(true)
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.active()?;
        if !self.ffmpeg {
            self.collect_svt().map_err(|e| self.failure(e))?;
        }
        Ok(std::mem::take(&mut self.ready))
    }
    fn finish(&mut self) -> Result<Vec<HardwarePacket>, ExportError> {
        self.active()?;
        // The count sent at open triggers EOS in the child. It can already
        // have exited with the last packet and drain receipt in the socket.
        if !self.ring.submitted_all() {
            return Err(self.failure(bad("missing AV1 input pictures")));
        }
        while !self.ended {
            self.event(true).map_err(|e| self.failure(e))?;
        }
        Ok(std::mem::take(&mut self.ready))
    }
    fn reject(&mut self, _: &str) {
        self.ended = true;
        let _ = self.peer.child.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Simulate replies left in the socket by a helper that exited cleanly.
    // A successful process exit by itself must never publish a partial movie.
    pub(super) fn session(frames: u32) -> io::Result<(Job<'static>, UnixStream)> {
        session_with_stop(frames, None)
    }

    pub(super) fn session_with_stop(frames: u32, stop: Option<&AtomicBool>) -> io::Result<(Job<'_>, UnixStream)> {
        let (wire, other) = UnixStream::pair()?;
        wire.set_read_timeout(Some(POLL))?;
        let child = Command::new("/bin/true").spawn()?;
        let peer = Peer { child, wire: BufReader::with_capacity(SVT_READ_AHEAD, wire), stop };
        let ring = Ring::new(64, 64, frames)?;
        Ok((
            Job {
                peer,
                ring,
                ffmpeg: false,
                config: Vec::new(),
                description: String::new(),
                den: 1001,
                ready: Vec::new(),
                fragment: None,
                seed_room: None,
                dispatched: false,
                ended: false,
            },
            other,
        ))
    }

    #[test]
    fn short_writes_resume_at_the_suffix_and_never_restore_fallback() -> io::Result<()> {
        use io::ErrorKind::{BrokenPipe, Interrupted, TimedOut, WouldBlock};
        let command: Vec<_> = (0..28).collect();
        let mut received = Vec::new();
        let mut steps = [Ok(1), Err(Interrupted), Ok(4), Err(WouldBlock), Err(TimedOut)].into_iter();
        let mut started = false;
        write_message(
            &command,
            || Ok(()),
            |part| {
                let n = steps.next().unwrap_or(Ok(part.len()))?;
                received.extend_from_slice(&part[..n]);
                Ok(n)
            },
            &mut started,
        )?;
        assert_eq!(received, command);
        assert!(started);

        for ffmpeg in [false, true] {
            let command = if ffmpeg { &command[..] } else { &command[..4] };
            for accepted in [0, 1, command.len() - 1] {
                let (mut job, _peer) = session(1)?;
                job.ffmpeg = ffmpeg;
                let mut checks = 0;
                let result = write_message(
                    command,
                    || {
                        checks += 1;
                        if checks > 2 { Err(TimedOut.into()) } else { Ok(()) }
                    },
                    |part| {
                        if accepted > 0 && part.len() == command.len() { Ok(accepted) } else { Err(WouldBlock.into()) }
                    },
                    &mut job.dispatched,
                );
                assert_eq!(result.unwrap_err().kind(), TimedOut);
                assert_eq!(job.no_input_dispatched(), accepted == 0);
                // A subsequent write error cannot undo previously accepted bytes.
                let result = write_message(command, || Ok(()), |_| Err(BrokenPipe.into()), &mut job.dispatched);
                assert!(result.is_err());
                assert_eq!(job.no_input_dispatched(), accepted == 0);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_first_slot_failure_or_closed_socket_allows_only_a_fresh_encoder() -> io::Result<()> {
        for (ffmpeg, fail_upload) in [(false, true), (false, false), (true, true), (true, false)] {
            let (mut job, wire) = session(1)?;
            job.ffmpeg = ffmpeg;
            if fail_upload {
                job.ring.file = File::open(format!("/proc/self/fd/{}", job.ring.file.as_raw_fd()))?;
            } else {
                drop(wire);
            }
            assert!(matches!(job.submit(&[90; 4096], &[120; 1024], &[145; 1024]), Err(ExportError::Encode(_))));
            assert!(job.no_input_dispatched());
            assert!(job.submit(&[90; 4096], &[120; 1024], &[145; 1024]).is_err());
            assert!(job.finish().is_err());
        }
        Ok(())
    }

    #[test]
    fn svt_collects_a_buffered_packet_before_a_split_delimiter_and_checks_buffered_eof() -> io::Result<()> {
        use craft_video::av1;
        let mut encoder = av1::Encoder::new(av1::EncoderConfig::new(64, 64, 30, 1)).unwrap();
        let picture = av1::Frame { y: &[90; 4096], u: &[120; 1024], v: &[145; 1024], y_stride: 64, uv_stride: 32 };
        let samples = [(); 3].map(|_| encoder.encode(&picture).unwrap().data);
        let mut replies = Vec::new();
        let mut split = 0;
        for (i, sample) in samples.iter().enumerate() {
            let index = i as u32;
            replies.extend([0, index, 1, index, sample.len() as u32 + 2].into_iter().flat_map(u32::to_le_bytes));
            replies.push(0x12);
            if i == 1 {
                split = replies.len();
            }
            replies.push(0);
            replies.extend_from_slice(sample);
        }
        replies.extend([2u32, 3].into_iter().flat_map(u32::to_le_bytes));
        for trailing in [false, true] {
            let (mut job, mut wire) = session(3)?;
            wire.set_read_timeout(Some(STALL))?;
            for _ in 0..2 {
                job.submit(picture.y, picture.u, picture.v).unwrap();
            }
            wire.read_exact(&mut [0; 8])?;
            // The first credit wait reads this burst. Collection must not
            // wait for the tail, which the peer has not sent yet.
            wire.write_all(&replies[..split])?;
            assert!(job.repeat_planar(0).unwrap());
            wire.read_exact(&mut [0; 4])?;
            let early = job.take_packets().unwrap();
            assert_eq!(early.len(), 1);
            assert_eq!(early[0].data, samples[0]);
            assert!(job.take_packets().unwrap().is_empty());
            let mut tail = replies[split..].to_vec();
            if trailing {
                tail.push(0);
            }
            wire.write_all(&tail)?;
            drop(wire);
            if trailing {
                assert!(job.finish().is_err());
            } else {
                let rest = job.finish().unwrap();
                assert_eq!(rest.len(), 2);
                for (i, packet) in rest.iter().enumerate() {
                    assert_eq!(packet.data, samples[i + 1]);
                    assert_eq!(packet.pts, (i as i64 + 1) * job.den);
                }
            }
            assert!(!job.no_input_dispatched());
            assert!(job.take_packets().is_err());
        }
        Ok(())
    }

    #[test]
    fn ffmpeg_fragmented_drain_requires_the_entire_packet_end_and_clean_exit() -> io::Result<()> {
        use craft_video::av1;
        let mut encoder = av1::Encoder::new(av1::EncoderConfig::new(64, 64, 30, 1)).unwrap();
        let picture = av1::Frame { y: &[90; 4096], u: &[120; 1024], v: &[145; 1024], y_stride: 64, uv_stride: 32 };
        let key = encoder.encode(&picture).unwrap().data;
        let mut reply: Vec<_> = [0, 0, 1, 0, key.len() as u32 + 2].into_iter().flat_map(u32::to_le_bytes).collect();
        reply.extend([0x12, 0]);
        reply.extend_from_slice(&key);
        let packet_end = reply.len();
        reply.extend([2u32, 1].into_iter().flat_map(u32::to_le_bytes));
        let complete = reply.len();
        reply.push(0);
        for (len, exit_ok) in [(packet_end - 1, true), (complete - 1, true), (complete + 1, true), (complete, false), (complete, true)] {
            let (mut job, mut wire) = session(1)?;
            job.ffmpeg = true;
            if !exit_ok {
                job.peer.child.wait()?;
                job.peer.child = Command::new("/bin/false").spawn()?;
            }
            job.submit(&[90; 4096], &[120; 1024], &[145; 1024]).unwrap();
            assert!(job.take_packets().unwrap().is_empty());
            wire.set_read_timeout(Some(STALL))?;
            wire.read_exact(&mut [0; 28])?;
            // Split a payload across a poll timeout. Exit may precede the final read.
            wire.write_all(&reply[..23])?;
            let tail = &reply[23..len];
            let (result, written) = std::thread::scope(|scope| {
                let writer = scope.spawn(move || {
                    if len == complete && exit_ok {
                        std::thread::sleep(POLL * 2);
                    }
                    wire.write_all(tail)
                });
                (job.finish(), writer.join().unwrap())
            });
            written?;
            if len == complete && exit_ok {
                let packets = result.unwrap();
                assert_eq!(packets.len(), 1);
                assert!(packets[0].key);
                assert_eq!(packets[0].data, key);
            } else {
                assert!(result.is_err());
            }
            assert!(!job.no_input_dispatched());
            assert!(job.take_packets().is_err());
        }
        Ok(())
    }

    #[test]
    fn ffmpeg_updates_only_released_slot_ranges_and_requires_a_complete_drain() -> io::Result<()> {
        let (mut job, mut wire) = session(4)?;
        job.ffmpeg = true;
        wire.set_read_timeout(Some(STALL))?;
        let full = [0, 4096, 0, 1024, 0, 1024];
        let patch = [63, 3, 1, 1, 0, 0];
        for (i, ranges) in [full, full, patch, [0; 6]].into_iter().enumerate() {
            if i < 2 {
                job.submit(&[95; 4096], &[128; 1024], &[128; 1024]).unwrap();
            } else {
                wire.write_all(&0u32.to_le_bytes())?;
                wire.write_all(&((i - 2) as u32).to_le_bytes())?;
                if i == 2 {
                    assert!(job.patch_planar(0, [(63, &[21, 42, 63]), (1, &[200]), (0, &[])]).unwrap());
                } else {
                    assert!(job.repeat_planar(1).unwrap());
                }
            }
            for expected in std::iter::once(i as u32).chain(ranges) {
                let mut buf = [0; 4];
                wire.read_exact(&mut buf)?;
                assert_eq!(u32::from_le_bytes(buf), expected);
            }
        }
        drop(wire);
        assert!(job.finish().is_err());
        assert!(job.take_packets().is_err());
        Ok(())
    }

    #[test]
    fn ffmpeg_rejects_a_stale_generation_before_exposing_a_patch() -> io::Result<()> {
        let (mut job, mut wire) = session(3)?;
        job.ffmpeg = true;
        wire.set_read_timeout(Some(STALL))?;
        for _ in 0..2 {
            job.submit(&[32; 4096], &[128; 1024], &[128; 1024]).unwrap();
        }
        wire.read_exact(&mut [0; 56])?;
        wire.write_all(&[0; 8])?;
        assert!(job.patch_planar(1, [(0, &[9]), (0, &[]), (0, &[])]).is_err());
        drop(job);
        assert_eq!(wire.read(&mut [0; 1])?, 0);
        Ok(())
    }

    #[test]
    fn failed_patch_cannot_replay_a_partially_written_generation() -> io::Result<()> {
        let (mut job, mut wire) = session(4)?;
        wire.set_read_timeout(Some(STALL))?;
        for _ in 0..2 {
            job.submit(&[32; 4096], &[128; 1024], &[128; 1024]).unwrap();
        }
        wire.read_exact(&mut [0; 8])?;
        wire.write_all(&[0; 8])?; // consumed 0, both packets still pending
        job.ring.file = File::open(format!("/proc/self/fd/{}", job.ring.file.as_raw_fd()))?;
        assert!(job.patch_planar(0, [(0, &[]), (0, &[128]), (0, &[])]).is_err());
        assert!(job.repeat_planar(0).is_err());
        assert!(job.take_packets().is_err());
        assert!(job.finish().is_err());
        drop(job);
        assert_eq!(wire.read(&mut [0; 1])?, 0);
        Ok(())
    }

    #[test]
    fn retained_input_sends_new_ordinals_and_still_requires_packets() -> io::Result<()> {
        let (mut job, mut wire) = session(4)?;
        wire.set_read_timeout(Some(STALL))?;
        for i in 0u32..4 {
            if i < 2 {
                job.submit(&[32 + i as u8; 4096], &[128; 1024], &[128; 1024]).unwrap();
            } else {
                wire.write_all(&0u32.to_le_bytes())?;
                wire.write_all(&(i - 2).to_le_bytes())?;
                assert!(job.repeat_planar(u64::from(i - 2)).unwrap());
            }
            let mut command = [0; 4];
            wire.read_exact(&mut command)?;
            assert_eq!(u32::from_le_bytes(command), i);
        }
        // All slots released and a clean exit, but no encoded pictures.
        for word in [0u32, 2, 0, 3, 2, 4] {
            wire.write_all(&word.to_le_bytes())?;
        }
        drop(wire);
        assert!(job.finish().is_err());
        Ok(())
    }

    #[test]
    fn clean_exit_with_bad_or_incomplete_replies_is_terminal() -> io::Result<()> {
        for words in [
            &[0, 0, 2, 1][..], // release then EOS without a packet
            &[1, 0, 1],        // packet before consumption
            &[0, 0, 1, 0, 0],  // empty packet
            &[0, 0, 1, 0, 8],  // truncated packet
            &[0, 0, 1, 0, u32::MAX],
        ] {
            let (mut job, mut wire) = session(1)?;
            job.submit(&[16; 4096], &[128; 1024], &[128; 1024]).unwrap();
            let mut command = [0; 4];
            wire.read_exact(&mut command)?;
            for word in words {
                wire.write_all(&word.to_le_bytes())?;
            }
            drop(wire);
            assert!(job.finish().is_err());
            assert!(job.take_packets().is_err());
        }
        Ok(())
    }
}
