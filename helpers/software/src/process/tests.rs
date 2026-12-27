use super::*;
use crate::{I420, Picture, Provider, ring::Slots};
use std::cell::Cell;
use std::collections::HashSet;

fn request(frames: u32) -> Request {
    Request { provider: Provider::AomAv1Realtime8, width: 64, height: 64, fps_num: 30_000, fps_den: 1001, frames, target_kbps: 1000, keyint: 60, threads: 1 }
}

fn packet(index: u32, started: u32) -> Event<I420> {
    let picture = if index == 0 { Picture::Av1ShownKey } else { Picture::Av1ShownInter };
    Event::Packet(Packet { index, grid_pts: u64::from(index) * 1001, picture, bytes: vec![1] }, started)
}

#[test]
fn offline_svt_refuses_the_last_picture_credit_even_when_write_slots_recycle() -> io::Result<()> {
    let request = Request { provider: Provider::SvtAv1Offline(19), target_kbps: 0, ..request(WINDOW + 1) };
    let slots = Slots::reusable(request, (3 * request.width * request.height) as usize)?;
    let mut receipt = DrainReceipt::new(request, [0; 32], slots.usage);
    let (input, frames) = mpsc::sync_channel(1);
    let result = pump(
        input,
        || frames.try_recv().map(Event::Written).map_err(io::Error::other),
        &mut receipt,
        &AtomicBool::new(false),
        slots.free,
        |index, frame| {
            frame.pts = u64::from(index) * u64::from(request.fps_den);
            Ok(())
        },
        |_| panic!("a blocked encoder cannot release packets"),
    );
    assert!(result.unwrap_err().to_string().contains("pipe window"));
    assert_eq!(receipt.peak_outstanding, WINDOW);
    assert_eq!(receipt.packets, 0);
    Ok(())
}

#[test]
fn delayed_output_recycles_slots_without_releasing_picture_credits() -> io::Result<()> {
    let request = request(WINDOW + 1);
    let budget = (3 * request.width * request.height) as usize;
    let slots = Slots::reusable(request, budget)?;
    let mut receipt = DrainReceipt::new(request, [0; 32], slots.usage);
    let (input, frames) = mpsc::sync_channel(1);
    let mut buffers = HashSet::new();
    let filled = Cell::new(0);
    let mut taken = 0;
    let mut pending = VecDeque::new();
    let mut consumed = 0;
    pump(
        input,
        || {
            if let Some(event) = pending.pop_front() {
                if taken == WINDOW {
                    // No speculative extra picture at the window boundary.
                    assert_eq!(filled.get(), taken);
                    assert!(matches!(frames.try_recv(), Err(mpsc::TryRecvError::Empty)));
                }
                return Ok(event);
            }
            let frame = frames.try_recv().map_err(io::Error::other)?;
            if taken == 0 {
                assert!(filled.get() > 1, "next slot should already be ready");
            }
            assert_eq!(frame.y[0], taken as u8);
            taken += 1;
            if taken == WINDOW {
                pending.push_back(packet(0, taken));
            } else if taken == request.frames {
                assert!(matches!(frames.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
                // Output, including the last packet, can beat the last
                // write notification. Neither EOF nor count alone suffices.
                pending.extend((2..taken).map(|index| packet(index, taken)));
                pending.push_back(Event::Eof);
                pending.push_back(Event::Written(frame));
                pending.push_back(Event::InputClosed);
                return Ok(packet(1, taken));
            }
            Ok(Event::Written(frame))
        },
        &mut receipt,
        &AtomicBool::new(false),
        slots.free,
        |index, frame| {
            buffers.insert((frame.y.as_ptr(), frame.u.as_ptr(), frame.v.as_ptr()));
            frame.y.fill(index as u8);
            frame.pts = u64::from(index) * u64::from(request.fps_den);
            filled.set(index + 1);
            Ok(())
        },
        |packet| {
            assert_eq!(packet.index, consumed);
            consumed += 1;
            Ok(())
        },
    )?;
    let ring = receipt.ring.unwrap();
    assert_eq!(buffers.len(), ring.slots);
    assert!(ring.capacity_bytes <= budget);
    assert!(ring.reuses > 0);
    assert!(receipt.peak_outstanding as usize > ring.slots);
    assert_eq!(consumed, request.frames);
    assert_eq!(receipt.frames_written, consumed);
    assert!(pending.is_empty());
    Ok(())
}

#[test]
fn queued_input_does_not_authorize_a_packet() -> io::Result<()> {
    let request = request(1);
    let budget = (request.width * request.height * 3 / 2) as usize;
    let slots = Slots::reusable(request, budget)?;
    let mut receipt = DrainReceipt::new(request, [0; 32], slots.usage);
    let (input, _frames) = mpsc::sync_channel(1);
    let error = pump(
        input,
        || Ok(packet(0, 0)),
        &mut receipt,
        &AtomicBool::new(false),
        slots.free,
        |_, _| Ok(()),
        |_| panic!("packet escaped before writer took its frame"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn owned_source_gets_the_completed_planes_back_even_before_first_output() -> io::Result<()> {
    let request = request(2);
    let mut receipt = DrainReceipt::new(request, [0; 32], None);
    let (input, frames) = mpsc::sync_channel::<I420>(1);
    let mut pending = VecDeque::new();
    let mut original = None;
    pump(
        input,
        || {
            if let Some(event) = pending.pop_front() {
                return Ok(event);
            }
            let frame = frames.try_recv().map_err(io::Error::other)?;
            if frame.pts != 0 {
                assert_eq!(frame.y[0], 99);
                pending.extend([packet(0, 2), packet(1, 2), Event::InputClosed, Event::Eof]);
            }
            Ok(Event::Written(frame))
        },
        &mut receipt,
        &AtomicBool::new(false),
        Slots::owned().free,
        |index, frame| {
            if index == 0 {
                frame.y = vec![42; 64 * 64];
                frame.u = vec![90; 32 * 32];
                frame.v = vec![150; 32 * 32];
                original = Some((frame.y.as_ptr(), frame.u.as_ptr(), frame.v.as_ptr()));
            } else {
                assert_eq!(original, Some((frame.y.as_ptr(), frame.u.as_ptr(), frame.v.as_ptr())));
                assert_eq!((frame.y[0], frame.u[0], frame.v[0]), (42, 90, 150));
                frame.y.fill(99);
            }
            frame.pts = u64::from(index) * u64::from(request.fps_den);
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert_eq!(receipt.packets, request.frames);
    assert!(receipt.peak_outstanding > 1);
    Ok(())
}

#[test]
fn only_clean_master_synthesis_supplies_a_reopenable_private_table() -> io::Result<()> {
    let receipt = |provider| DrainReceipt::new(Request { provider, ..request(2) }, [0; 32], None);
    for provider in [Provider::AomAv1Realtime8, Provider::AomAv1Realtime10, Provider::AomAv1Good6, Provider::SvtAv1P10Grain8] {
        let mut plain = receipt(provider);
        let args = plain.argv.clone();
        assert!(grain::attach(&mut plain)?.is_none());
        assert_eq!(plain.argv, args);
    }
    let open = || -> io::Result<_> {
        let mut job = receipt(Provider::AomAv1LumaGrain);
        let file = grain::attach(&mut job)?.expect("grain table");
        let path = job.argv.iter().find_map(|arg| arg.strip_prefix("--film-grain-table=")).expect("table argument").to_owned();
        Ok((file, path))
    };
    let (trial, first) = open()?;
    let (_movie, second) = open()?;
    assert_ne!(first, second);
    let bytes = std::fs::read(&first)?;
    assert!(bytes.starts_with(b"filmgrn1\n"));
    drop(trial);
    assert_eq!(std::fs::read(&second)?, bytes);
    Ok(())
}

#[test]
fn kvazaar_output_and_eof_cannot_mask_a_short_final_chroma_write() -> io::Result<()> {
    let movie = Request { provider: Provider::KvazaarHevcFast, ..request(1) };
    let slots = Slots::reusable(movie, 6144)?;
    let mut receipt = DrainReceipt::new(movie, [0; 32], slots.usage);
    let (input, frames) = mpsc::sync_channel(1);
    let (events, done) = mpsc::sync_channel(1);
    let started = AtomicU32::new(0);
    let mut frames = Some(frames);
    let mut pending = VecDeque::new();
    let result = pump(
        input,
        || {
            if let Some(frames) = frames.take() {
                // The real writer runs out of space one byte before the end
                // of V. Deliver both reader events before its error.
                let mut short = [0u8; 4096 + 1024 + 1023];
                let error = write_frames(&mut short[..], frames, &events, &started, movie).err().expect("short pipe");
                assert_eq!(error.kind(), io::ErrorKind::WriteZero);
                assert!(done.try_recv().is_err());
                let idr = Packet { index: 0, grid_pts: 0, picture: Picture::HevcIdr, bytes: vec![1] };
                pending.push_back(Ok(Event::Packet(idr, started.load(Ordering::Acquire))));
                pending.push_back(Ok(Event::Eof));
                pending.push_back(Err(error));
            }
            pending.pop_front().expect("unexpected event request")
        },
        &mut receipt,
        &AtomicBool::new(false),
        slots.free,
        |_, _| Ok(()),
        |_| Ok(()),
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WriteZero);
    assert_eq!(receipt.frames_written, 0);
    assert!(receipt.validate(movie, [0; 32]).is_err());
    Ok(())
}

#[test]
fn shared_writer_uses_original_planes_even_on_short_writes_and_rejects_invalid_views_before_credit() -> io::Result<()> {
    use std::sync::Arc;

    struct Shared(Arc<I420>);
    impl InputPicture for Shared {
        fn view(&self) -> io::Result<crate::InputView<'_>> {
            self.0.view()
        }
    }

    struct Short<'a> {
        original: [&'a [u8]; 3],
        plane: usize,
        offset: usize,
        output: Vec<u8>,
    }
    impl Write for Short<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let remaining = &self.original[self.plane][self.offset..];
            assert!(std::ptr::eq(bytes, remaining));
            let count = bytes.len().min(73);
            self.output.extend_from_slice(&bytes[..count]);
            self.offset += count;
            if self.offset == self.original[self.plane].len() {
                self.plane += 1;
                self.offset = 0;
            }
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let r = request(2);
    let frame = Arc::new(I420 { pts: 1001, y: vec![41; 4096], u: vec![88; 1024], v: vec![210; 1024] });
    let mut sink = Short { original: frame.view()?.planes, plane: 0, offset: 0, output: Vec::new() };
    let started = AtomicU32::new(0);
    let picture = Shared(Arc::clone(&frame));
    assert!(write_picture(&mut sink, &picture, r, 0, &started).is_err());
    let short = Shared(Arc::new(I420 { pts: 1001, y: vec![41; 4096], u: vec![88; 1024], v: vec![210; 1023] }));
    assert!(write_picture(&mut sink, &short, r, 1, &started).is_err());
    assert_eq!(started.load(Ordering::Relaxed), 0);
    assert!(sink.output.is_empty());
    write_picture(&mut sink, &picture, r, 1, &started)?;
    assert_eq!(started.load(Ordering::Relaxed), 1);
    assert_eq!(sink.output, sink.original.concat());
    Ok(())
}

#[test]
fn shared_picture_survives_short_writes_and_returns_only_after_chroma() -> io::Result<()> {
    use std::sync::Arc;

    struct Shared(Arc<I420>);
    impl InputPicture for Shared {
        fn view(&self) -> io::Result<crate::InputView<'_>> {
            self.0.view()
        }
    }

    struct Short<'a> {
        bytes: Vec<u8>,
        done: &'a mpsc::Receiver<io::Result<Event<Shared>>>,
    }
    impl Write for Short<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert!(matches!(self.done.try_recv(), Err(mpsc::TryRecvError::Empty)));
            let n = bytes.len().min(17);
            self.bytes.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let original = Arc::new(I420 { pts: 0, y: vec![40; 4096], u: vec![99; 1024], v: vec![143; 1024] });
    let (send, frames) = mpsc::sync_channel(1);
    let (events, done) = mpsc::sync_channel(1);
    let started = AtomicU32::new(0);
    send.send(Shared(Arc::clone(&original))).map_err(disconnected)?;
    drop(send);
    let mut sink = Short { bytes: Vec::new(), done: &done };
    assert!(matches!(write_frames(&mut sink, frames, &events, &started, request(1))?, Event::InputClosed));
    assert_eq!(sink.bytes, original.view()?.planes.concat());
    let Event::Written(Shared(returned)) = done.try_recv().unwrap()? else { panic!("missing writer credit") };
    assert!(Arc::ptr_eq(&original, &returned));
    Ok(())
}

#[test]
fn malformed_input_never_starts_a_write_or_releases_a_credit() {
    for (pts, v) in [(1001, 1024), (0, 1023), (0, 1025)] {
        let (send, frames) = mpsc::sync_channel(1);
        let (events, done) = mpsc::sync_channel(1);
        let started = AtomicU32::new(0);
        let mut sink = Vec::new();
        send.send(I420 { pts, y: vec![16; 4096], u: vec![128; 1024], v: vec![128; v] }).unwrap();
        drop(send);
        assert!(write_frames(&mut sink, frames, &events, &started, request(1)).is_err());
        assert_eq!(started.load(Ordering::Acquire), 0);
        assert!(sink.is_empty() && done.try_recv().is_err());
    }
}

#[test]
fn packed_hevc_never_writes_a_planar_picture_or_the_wrong_depth() -> io::Result<()> {
    for (provider, step) in [(Provider::FfmpegX265Nv12, 1), (Provider::FfmpegX265P010, 2)] {
        let movie = Request { provider, ..request(1) };
        let frame = I420 { pts: 0, y: vec![64; 4096 * step], u: vec![128; 2048 * step], v: Vec::new() };
        let mut sink = Vec::new();
        let started = AtomicU32::default();
        let wrong = Request { provider: if step == 1 { Provider::FfmpegX265P010 } else { Provider::FfmpegX265Nv12 }, ..movie };
        assert!(write_picture(&mut sink, &frame, wrong, 0, &started).is_err());
        let planar = I420 { pts: 0, y: vec![64; 4096], u: vec![128; 1024], v: vec![128; 1024] };
        assert!(write_picture(&mut sink, &planar, movie, 0, &started).is_err());
        assert_eq!(started.load(Ordering::Acquire), 0);
        assert!(sink.is_empty());
        write_picture(&mut sink, &frame, movie, 0, &started)?;
        assert_eq!(sink, [frame.y, frame.u].concat());
    }
    Ok(())
}

#[test]
fn an_exited_truncated_or_stalled_child_never_completes_a_packed_movie() -> io::Result<()> {
    let job = Request { provider: Provider::FfmpegX265Nv12, ..request(1) };
    for (binary, args, stop) in
        [("/bin/false", vec![], false), ("/bin/sh", vec!["-c", "printf '\\000\\000\\001\\106\\001\\020'"], false), ("/bin/sleep", vec!["60"], true)]
    {
        let mut receipt = DrainReceipt::new(job, [0; 32], None);
        receipt.argv = args.into_iter().map(str::to_owned).collect();
        let cancel = AtomicBool::new(false);
        let error = stream(
            &File::open(binary)?,
            &mut receipt,
            &cancel,
            Slots::<I420>::owned().free,
            |_, frame| {
                frame.y.resize(4096, 96);
                frame.u.resize(2048, 128);
                cancel.store(stop, Ordering::Relaxed);
                Ok(())
            },
            |_| panic!("a partial access unit escaped"),
        )
        .unwrap_err();
        assert_eq!(error.kind() == io::ErrorKind::Interrupted, stop);
    }
    Ok(())
}

#[test]
fn missing_or_wrong_ffmpeg_pin_refuses_before_input_or_output() -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let dir = std::env::temp_dir().join(format!("effectcraft-ffmpeg-pin-{}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let executable = dir.join("ffmpeg");
    let hashed = Cell::new(false);
    let attempt = |provider| {
        crate::encode(
            Request { provider, ..request(1) },
            crate::Install { executable: &executable, expected_sha256: [1; 32] },
            |_| {
                hashed.set(true);
                Ok([2; 32])
            },
            &AtomicBool::new(false),
            |_| panic!("unverified helper consumed input"),
            |_| panic!("unverified helper published output"),
        )
        .unwrap_err()
    };
    assert_eq!(attempt(Provider::FfmpegX265Nv12).kind(), io::ErrorKind::NotFound);
    assert!(!hashed.get());
    // Original synthetic signature only. No executable code or installed codec.
    File::options().create_new(true).write(true).mode(0o700).open(&executable)?.write_all(b"\x7fELF")?;
    for provider in [Provider::FfmpegAomRealtime8, Provider::FfmpegX265Nv12, Provider::FfmpegX265P010] {
        hashed.set(false);
        assert_eq!(attempt(provider).kind(), io::ErrorKind::InvalidInput);
        assert!(hashed.get());
    }
    std::fs::remove_file(executable)?;
    std::fs::remove_dir(dir)
}
