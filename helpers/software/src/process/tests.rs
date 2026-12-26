use super::*;
use crate::{Picture, Provider, Request, ring::Slots};
use std::cell::Cell;
use std::collections::HashSet;

fn request(frames: u32) -> Request {
    Request { provider: Provider::AomAv1Realtime8, width: 64, height: 64, fps_num: 30_000, fps_den: 1001, frames, target_kbps: 1000, keyint: 60, threads: 1 }
}

fn packet(index: u32, started: u32) -> Event {
    let picture = if index == 0 { Picture::Av1ShownKey } else { Picture::Av1ShownInter };
    Event::Packet(Packet { index, grid_pts: u64::from(index) * 1001, picture, bytes: vec![1] }, started)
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
