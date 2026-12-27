//! Synthetic protocol transcripts only. Packet bytes are opaque markers, never AV1 samples.

use effectcraft_engine::raster::yuv::Planes;
use effectcraft_export::encoder_helper::{Av1Config, Backend, OpenReceipt, PROTOCOL};
use effectcraft_project::ProjectSettings;
use effectcraft_project::render_queue::{FieldRender, OutputFormat, OutputModule};
use effectcraft_time::FrameRate;

use super::*;

fn stream() -> (Mp4Request, Message) {
    let om = OutputModule::for_format(OutputFormat::Av1);
    let project = ProjectSettings::default();
    let rate = FrameRate::new(30_000, 1001);
    let req = Mp4Request::new(Backend::LibAom, &om, FieldRender::Off, &project, (3, 3), rate, 6).unwrap();
    let mut config = Av1Config::from_output(&om, &project, (3, 3), rate, Some(6)).unwrap();
    config.level_idx = Some(9);
    let receipt = OpenReceipt { backend: "libaom".into(), backend_version: "test".into(), config, delay: 1, av1c: [0x81, 9, 0x0c, 0] };
    (req, Message::Opened(receipt))
}

fn hello() -> Message {
    Message::Hello { protocol: PROTOCOL, helper_version: "test".into(), backends: vec!["svt-av1".into(), "libaom".into()] }
}

fn picture(index: u8) -> Picture {
    (i64::from(index) * 1001, Frame420::Bits8(Planes { y: vec![index; 9], u: vec![index + 10; 4], v: vec![index + 20; 4] }))
}

fn packet(pts: i64) -> Message {
    Message::Packet { pts, dts: pts, keyframe: pts == 0, bytes: vec![1] }
}

#[test]
fn short_exchange_writes_resume_inside_the_next_plane_after_an_interrupt() {
    struct SplitWrite {
        bytes: Vec<u8>,
        interrupt: bool,
    }

    impl Write for SplitWrite {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_vectored(&[IoSlice::new(buf)])
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            let before = self.bytes.len();
            if before > 0 && std::mem::take(&mut self.interrupt) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Split the first write two bytes into U and the second inside V.
            let limit = if before == 0 { 11 } else { 3 };
            self.bytes.extend(bufs.iter().flat_map(|buf| buf.iter().copied()).take(limit));
            Ok(self.bytes.len() - before)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let planes = Planes { y: (0..9).collect(), u: (9..13).collect(), v: (13..17).collect() };
    let picture = PendingPicture::new((0, Frame420::Bits8(planes)), (3, 3)).unwrap();
    let mut out = SplitWrite { bytes: Vec::new(), interrupt: true };
    picture.write_planes(&mut out, 17, &AtomicBool::new(false)).unwrap();
    assert_eq!(out.bytes, (0..17).collect::<Vec<u8>>());
}

#[test]
fn a_slot_mismatch_writes_nothing_and_a_partial_slot_cannot_succeed() {
    let frame = || PendingPicture::new(picture(0), (3, 3)).unwrap();
    for size in [16, 18] {
        let mut out = Vec::new();
        assert!(frame().write_planes(&mut out, size, &AtomicBool::new(false)).is_err());
        assert!(out.is_empty());
    }
    let mut short = [0u8; 16];
    let err = frame().write_planes(&mut short.as_mut_slice(), 17, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WriteZero);
}

#[test]
fn shutdown_during_a_slot_write_prevents_retries_and_submission() {
    struct StopDuringWrite<'a> {
        stop: &'a AtomicBool,
        written: usize,
    }

    impl Write for StopDuringWrite<'_> {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("expected a vectored offer");
        }

        fn write_vectored(&mut self, _: &[IoSlice<'_>]) -> io::Result<usize> {
            assert!(!self.stop.swap(true, Ordering::Release), "retried after shutdown");
            if self.written == 0 { Err(io::ErrorKind::Interrupted.into()) } else { Ok(self.written) }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    for written in [0, 11, 17] {
        let stop = AtomicBool::new(false);
        let frame = PendingPicture::new(picture(0), (3, 3)).unwrap();
        let err = frame.write_planes(&mut StopDuringWrite { stop: &stop, written }, 17, &stop).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}

#[test]
fn a_cancelled_control_prefix_is_never_replayed_or_completed() {
    struct Pipe<'a> {
        stop: &'a AtomicBool,
        bytes: Vec<u8>,
    }

    impl Write for Pipe<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = buf.len().min(2);
            self.bytes.extend_from_slice(&buf[..n]);
            self.stop.store(true, Ordering::Release);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("flushed an incomplete control");
        }
    }

    let stop = AtomicBool::new(false);
    let mut pipe = Pipe { stop: &stop, bytes: Vec::new() };
    let frame = Message::Frame { slot: 1, pts: 1001 };
    let mut reference = Vec::new();
    frame.write_to(&mut reference).unwrap();
    let err = send_control(&mut pipe, frame, &stop).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(pipe.bytes, &reference[..2]);
}

// A sequential script does not offer a future reply during an earlier read.
// Tests of coalesced replies below supply explicit bursts instead.
struct Fragments<'a> {
    bytes: &'a [u8],
    interrupt_eof: bool,
}

impl Read for Fragments<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.bytes.is_empty() && std::mem::take(&mut self.interrupt_eof) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = buf.len().min(1);
        self.bytes.read(&mut buf[..n])
    }
}

fn replay(
    replies: impl IntoIterator<Item = Message>,
    frames: impl Iterator<Item = Picture>,
    consume: impl FnMut(Message) -> io::Result<()>,
    file: &File,
    sent: &mut Vec<u8>,
) -> io::Result<()> {
    let mut input = Vec::new();
    for reply in replies {
        reply.write_to(&mut input)?;
    }
    replay_input(Fragments { bytes: &input, interrupt_eof: false }, frames, consume, file, sent, &AtomicBool::new(false))
}

fn replay_input(
    input: impl Read + Send,
    frames: impl Iterator<Item = Picture>,
    consume: impl FnMut(Message) -> io::Result<()>,
    file: &File,
    sent: &mut Vec<u8>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let (req, _) = stream();
    file.set_len(req.exchange_bytes(4)? as u64)?;
    let file = file.try_clone()?;
    thread::scope(|scope| {
        let (tx, events) = sync_channel(1);
        scope.spawn(move || {
            let result = transfer(req, 4, file, input, sent, &tx, stop);
            let _ = tx.send(Event::Done(result));
        });
        pump(&events, &AtomicBool::new(false), || Ok(()), &mut frames.map(Ok), consume)
    })
}

fn burst(messages: impl IntoIterator<Item = Message>) -> io::Cursor<Vec<u8>> {
    let mut bytes = Vec::new();
    for message in messages {
        message.write_to(&mut bytes).unwrap();
    }
    io::Cursor::new(bytes)
}

#[test]
fn a_buffered_reply_cannot_claim_a_later_submission_or_reused_slot() {
    // With delay one, the first read after two submissions releases slot 1.
    // The third picture reuses it before the worker parses the entire burst.
    let third = || Message::Frame { slot: 1, pts: 2002 };
    for pair in [[packet(2002), third()], [third(), packet(2002)]] {
        let mut tail = burst(pair).into_inner();
        Message::Frame { slot: 0, pts: 0 }.write_to(&mut tail).unwrap();
        Message::Flush.write_to(&mut tail).unwrap();
        // The first byte is enough to establish that the reply arrived too
        // early, even when the remaining bytes arrive during Flush.
        for early in [0, 1] {
            let mut batch = burst([Message::Frame { slot: 1, pts: 1001 }, packet(0), packet(1001)]);
            batch.get_mut().extend_from_slice(&tail[..early]);
            let input = burst([hello()]).chain(burst([stream().1])).chain(batch).chain(&tail[early..]);
            let mut packets = Vec::new();
            let consume = |message| {
                if let Message::Packet { pts, .. } = message {
                    packets.push(pts);
                }
                Ok(())
            };
            let file = tempfile::tempfile().unwrap();
            let result = replay_input(input, (0..3).map(picture), consume, &file, &mut Vec::new(), &AtomicBool::new(false));
            if early == 0 {
                result.unwrap();
                assert_eq!(packets, [0, 1001, 2002]);
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
                assert_eq!(packets, [0, 1001]);
            }
        }
    }
}

#[test]
fn a_receipt_buffered_with_hello_cannot_open_the_stream() {
    let input = burst([hello(), stream().1]).chain(burst([Message::Flush]));
    let frames = std::iter::from_fn(|| panic!("pulled after unsolicited receipt"));
    let file = tempfile::tempfile().unwrap();
    let err = replay_input(input, frames, |_| panic!("accepted unsolicited receipt"), &file, &mut Vec::new(), &AtomicBool::new(false)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn buffered_tail_packets_are_valid_but_flush_must_follow_the_request() {
    let flush = burst([Message::Flush]).into_inner();
    for early in [0, 1] {
        let mut batch = burst([Message::Frame { slot: 0, pts: 0 }, Message::Frame { slot: 1, pts: 1001 }, packet(0), packet(1001)]);
        batch.get_mut().extend_from_slice(&flush[..early]);
        let input = burst([hello()]).chain(burst([stream().1])).chain(batch).chain(&flush[early..]);
        let mut packets = Vec::new();
        let consume = |message| {
            if let Message::Packet { pts, .. } = message {
                packets.push(pts);
            }
            Ok(())
        };
        let mut sent = Vec::new();
        let result = replay_input(input, (0..2).map(picture), consume, &tempfile::tempfile().unwrap(), &mut sent, &AtomicBool::new(false));
        assert_eq!(packets, [0, 1001]);
        if early == 0 {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            let mut commands = sent.as_slice();
            while !commands.is_empty() {
                assert_ne!(Message::read_from(&mut commands).unwrap(), Message::Close);
            }
        }
    }
}

#[test]
fn fragmented_packets_arrive_before_the_next_pull_and_survive_drain() {
    let mut wire = Vec::new();
    hello().write_to(&mut wire).unwrap();
    stream().1.write_to(&mut wire).unwrap();
    let mut expected = Vec::new();
    for i in 0..32u8 {
        let pts = i64::from(i) * 1001;
        Message::Frame { slot: i % 2, pts }.write_to(&mut wire).unwrap();
        let bytes = vec![i; usize::from(i % 5) + 1];
        Message::Packet { pts, dts: pts, keyframe: true, bytes: bytes.clone() }.write_to(&mut wire).unwrap();
        expected.push(bytes);
    }
    Message::Flush.write_to(&mut wire).unwrap();

    let delivered = std::cell::Cell::new(0);
    let frames = (0..32u8).map(|i| {
        assert_eq!(delivered.get(), usize::from(i.saturating_sub(1)));
        picture(i)
    });
    let mut retained = Vec::new();
    let consume = |message| {
        if let Message::Packet { bytes, .. } = message {
            retained.push(bytes);
            delivered.set(retained.len());
        }
        Ok(())
    };
    let input = Fragments { bytes: &wire, interrupt_eof: true };
    replay_input(input, frames, consume, &tempfile::tempfile().unwrap(), &mut Vec::new(), &AtomicBool::new(false)).unwrap();
    assert_eq!(retained, expected);
}

#[test]
fn a_fragmented_drain_stops_on_shutdown_or_propagates_the_pipe_failure() {
    struct Tail<'a> {
        shutdown: Option<&'a AtomicBool>,
    }

    impl Read for Tail<'_> {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if let Some(stop) = self.shutdown.take() {
                stop.store(true, Ordering::Release);
                return Err(io::ErrorKind::Interrupted.into());
            }
            Err(io::ErrorKind::ConnectionReset.into())
        }
    }

    let mut wire = Vec::new();
    for message in [hello(), stream().1, Message::Frame { slot: 0, pts: 0 }, packet(0)] {
        message.write_to(&mut wire).unwrap();
    }
    wire.pop(); // Lose the last packet byte after the slot has been returned.
    for shutdown in [false, true] {
        let stop = AtomicBool::new(false);
        let input = Fragments { bytes: &wire, interrupt_eof: false }.chain(Tail { shutdown: shutdown.then_some(&stop) });
        let mut sent = Vec::new();
        let consume = |message| {
            assert!(matches!(message, Message::Opened(_)), "published a partial packet");
            Ok(())
        };
        let err = replay_input(input, std::iter::once(picture(0)), consume, &tempfile::tempfile().unwrap(), &mut sent, &stop).unwrap_err();
        assert_eq!(err.kind(), if shutdown { io::ErrorKind::ConnectionAborted } else { io::ErrorKind::ConnectionReset });
        let mut commands = sent.as_slice();
        assert!(matches!(Message::read_from(&mut commands).unwrap(), Message::Open { .. }));
        assert!(matches!(Message::read_from(&mut commands).unwrap(), Message::Frame { .. }));
        assert_eq!(Message::read_from(&mut commands).unwrap(), Message::Flush);
        assert!(commands.is_empty(), "sent Close after failed drain");
    }
}

#[test]
fn a_rejected_or_cancelled_delivery_cannot_pull_its_paired_input() {
    for first in [stream().1, packet(0)] {
        let abort = AtomicBool::new(false);
        let (tx, events) = sync_channel(1);
        let (reply, rx) = sync_channel(1);
        tx.send(Event::Input { first: Some(first), size: (3, 3), reply }).unwrap();
        drop(tx);
        let mut frames = std::iter::from_fn(|| panic!("pulled after failure"));
        let consume = |message| {
            if matches!(message, Message::Opened(_)) {
                return Err(io::Error::other("rejected"));
            }
            abort.store(true, Ordering::Release);
            Ok(())
        };
        let err = pump(&events, &abort, || Ok(()), &mut frames, consume).unwrap_err();
        if abort.load(Ordering::Acquire) {
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        } else {
            assert_eq!(err.to_string(), "rejected");
        }
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }
}

#[test]
fn a_returned_slot_waits_for_credit_and_a_retained_slot_keeps_its_pixels() {
    let (_, opened) = stream();
    let first = Message::Frame { slot: 0, pts: 0 };
    let second = Message::Frame { slot: 1, pts: 1001 };
    let third = Message::Frame { slot: 1, pts: 2002 };
    let replies = [hello(), opened, second, packet(0), packet(1001), first, third, packet(2002), Message::Flush];
    let mut file = tempfile::tempfile().unwrap();
    let mut sent = Vec::new();
    let mut received = Vec::new();
    replay(
        replies,
        (0..3).map(picture),
        |message| {
            received.push(message);
            Ok(())
        },
        &file,
        &mut sent,
    )
    .unwrap();
    assert_eq!(received, [stream().1, packet(0), packet(1001), packet(2002)]);
    let mut commands = sent.as_slice();
    assert!(matches!(Message::read_from(&mut commands).unwrap(), Message::Open { backend, .. } if backend == "libaom"));
    for (slot, pts) in [(0, 0), (1, 1001), (1, 2002)] {
        assert_eq!(Message::read_from(&mut commands).unwrap(), Message::Frame { slot, pts });
    }
    assert_eq!(Message::read_from(&mut commands).unwrap(), Message::Flush);
    assert_eq!(Message::read_from(&mut commands).unwrap(), Message::Close);
    assert!(commands.is_empty());
    file.rewind().unwrap();
    for i in [0, 2] {
        let Frame420::Bits8(p) = picture(i).1 else { panic!("expected 8-bit input") };
        let expected = [p.y, p.u, p.v].concat();
        let mut bytes = vec![0; expected.len()];
        file.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
}

#[test]
fn a_slot_echo_cannot_trigger_another_pull_while_a_packet_is_due() {
    let file = tempfile::tempfile().unwrap();
    let replies = [hello(), stream().1, Message::Frame { slot: 0, pts: 0 }, Message::Error { message: "encoder stopped".into() }];
    let mut pulled = 0;
    let frames = (0..3).inspect(|_| pulled += 1).map(picture);
    let err = replay(replies, frames, |_| Ok(()), &file, &mut Vec::new()).unwrap_err();
    assert_eq!(err.to_string(), "encoder stopped");
    assert_eq!(pulled, 2);
}

#[test]
fn refusal_never_pulls_pixels_and_bad_planes_never_send_frame() {
    let file = tempfile::tempfile().unwrap();
    let replies = [hello(), Message::Error { message: "unsupported delay".into() }];
    let never = std::iter::from_fn(|| panic!("requested pixels before acceptance"));
    assert!(replay(replies, never, |_| panic!("unexpected output"), &file, &mut Vec::new()).is_err());

    let wrong = Frame420::Bits8(Planes { y: vec![0; 9], u: vec![0; 3], v: vec![0; 5] });
    let mut sent = Vec::new();
    assert!(replay([hello(), stream().1], std::iter::once((0, wrong)), |_| Ok(()), &file, &mut sent).is_err());
    let mut commands = sent.as_slice();
    assert!(matches!(Message::read_from(&mut commands).unwrap(), Message::Open { .. }));
    assert!(commands.is_empty());
}

#[test]
fn a_pending_odd_picture_sheds_spare_capacity_and_moves_tight_planes() {
    let (pts, Frame420::Bits8(mut planes)) = picture(1) else { panic!("expected 8-bit input") };
    planes.y.reserve(4096);
    let chroma = planes.u.as_ptr();
    let mut frames = std::iter::once(Ok((pts, Frame420::Bits8(planes))));
    let (tx, events) = sync_channel(2);
    let (reply, rx) = sync_channel(1);
    tx.send(Event::Input { first: None, size: (3, 3), reply }).unwrap();
    tx.send(Event::Done(Ok(()))).unwrap();
    pump(&events, &AtomicBool::new(false), || Ok(()), &mut frames, |_| Ok(())).unwrap();

    let pending = rx.recv().unwrap().unwrap();
    let [y, u, v] = pending.planes.map(|plane| plane.into_vec());
    assert_eq!(pending.pts, pts);
    assert_eq!(y.capacity(), y.len());
    assert_eq!(u.as_ptr(), chroma);
    assert_eq!((y, u, v), (vec![1; 9], vec![11; 4], vec![21; 4]));
}

#[test]
fn unsupported_depth_and_malformed_planes_never_cross_the_input_channel() {
    for frame in [
        Frame420::Bits10(Planes { y: vec![0; 9], u: vec![0; 4], v: vec![0; 4] }),
        Frame420::Bits8(Planes { y: vec![0; 9], u: vec![0; 5], v: vec![0; 3] }),
    ] {
        let (tx, events) = sync_channel(1);
        let (reply, rx) = sync_channel(1);
        tx.send(Event::Input { first: None, size: (3, 3), reply }).unwrap();
        drop(tx);
        let mut frames = std::iter::once(Ok((0, frame)));
        let err = pump(&events, &AtomicBool::new(false), || Ok(()), &mut frames, |_| Ok(())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }
}

#[test]
fn flush_cannot_hide_lost_output_or_trailing_bytes() {
    let file = tempfile::tempfile().unwrap();
    for tail in [vec![Message::Flush], vec![packet(0), Message::Flush, Message::Close]] {
        let replies = [hello(), stream().1, Message::Frame { slot: 0, pts: 0 }].into_iter().chain(tail);
        assert!(replay(replies, std::iter::once(picture(0)), |_| Ok(()), &file, &mut Vec::new()).is_err());
    }
}

#[test]
fn cancellation_wins_over_a_queued_request_and_sink_failure_stops_the_stream() {
    let (tx, events) = sync_channel(1);
    let (reply, rx) = sync_channel(1);
    tx.send(Event::Input { first: None, size: (3, 3), reply }).unwrap();
    let err = pump(&events, &AtomicBool::new(true), || Ok(()), &mut std::iter::once(Ok(picture(0))), |_| Ok(())).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    drop(tx);
    drop(events);
    assert!(rx.recv().is_err());

    let replies = [hello(), stream().1, packet(0), Message::Frame { slot: 0, pts: 0 }, Message::Flush];
    let consume = |message| if matches!(message, Message::Packet { .. }) { Err(io::Error::other("sink failed")) } else { Ok(()) };
    let err = replay(replies, std::iter::once(picture(0)), consume, &tempfile::tempfile().unwrap(), &mut Vec::new()).unwrap_err();
    assert_eq!(err.to_string(), "sink failed");
}

const CHILD: &str = "EFFECTCRAFT_AV1_TEST_WAIT_FOR_EOF";

// Use this test binary as a process blocked on stdin, with no encoder installed.
fn waiting_child() -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "av1_transport::tests::cancelled_exit_wait_stops_the_direct_child"])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn cancellation_or_exit_inside_a_packet_callback_withholds_the_acknowledgement() {
    for cancel in [false, true] {
        let mut child = waiting_child();
        let process = std::cell::RefCell::new(Process(&mut child));
        let abort = AtomicBool::new(false);
        let (tx, events) = sync_channel(1);
        let (reply, ack) = sync_channel(1);
        tx.send(Event::Output(packet(0), reply)).unwrap();
        drop(tx);
        let consume = |_| {
            if cancel {
                abort.store(true, Ordering::Release);
            } else {
                // wait closes stdin, so the child sees EOF and exits successfully.
                assert!(process.borrow_mut().0.wait().unwrap().success());
            }
            Ok(())
        };
        let err = pump(&events, &abort, || process.borrow_mut().running(), &mut std::iter::empty(), consume).unwrap_err();
        assert_eq!(err.kind(), if cancel { io::ErrorKind::Interrupted } else { io::ErrorKind::BrokenPipe });
        assert_eq!(ack.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
    }
}

#[test]
fn a_clean_exit_permits_done_but_never_another_input_pull() {
    let mut child = waiting_child();
    assert!(child.wait().unwrap().success());
    let mut process = Process(&mut child);
    let abort = AtomicBool::new(false);
    let mut frames = std::iter::from_fn(|| panic!("pulled after helper exit"));
    let (tx, events) = sync_channel(1);
    let (reply, _rx) = sync_channel(1);
    tx.send(Event::Input { first: None, size: (3, 3), reply }).unwrap();
    let err = pump(&events, &abort, || process.running(), &mut frames, |_| Ok(())).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

    tx.send(Event::Done(Ok(()))).unwrap();
    pump(&events, &abort, || process.running(), &mut frames, |_| Ok(())).unwrap();
    process.finish(&abort).unwrap();
}

#[test]
fn cancelled_exit_wait_stops_the_direct_child() {
    if std::env::var_os(CHILD).is_some() {
        let _ = io::stdin().read_exact(&mut [0]);
        return;
    }
    let mut child = waiting_child();
    {
        let mut process = Process(&mut child);
        assert_eq!(process.finish(&AtomicBool::new(true)).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
    assert!(!child.try_wait().unwrap().unwrap().success());
}
