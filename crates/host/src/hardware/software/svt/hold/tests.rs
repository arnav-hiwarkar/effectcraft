//! A socket peer with real AV1 packets and all output delayed to drain.
//! No external encoder required. This exercises host replay, not SVT rate control.

use std::net::Shutdown;

use craft_video::av1::{self, EncoderConfig, decode::Decoder};
use effectcraft_software::Provider;

use super::*;

const Y: [u8; 4096] = [90; 4096];
const U: [u8; 1024] = [120; 1024];
const V: [u8; 1024] = [145; 1024];

fn session(receipt: bool, remaining: usize) -> io::Result<(Hold<'static>, UnixStream)> {
    stoppable(receipt, remaining, None)
}

fn stoppable(receipt: bool, remaining: usize, stop: Option<&AtomicBool>) -> io::Result<(Hold<'_>, UnixStream)> {
    let request =
        Request { provider: Provider::SvtAv1P10, width: 64, height: 64, frames: 9, keyint: 3, fps_num: 30000, fps_den: 1001, target_kbps: 1000, threads: 1 };
    let (job, mut wire) = super::super::tests::session_with_stop(request.keyint, stop)?;
    let mut cfg = EncoderConfig::new(64, 64, request.fps_num, request.fps_den);
    cfg.keyint = request.keyint;
    cfg.rate = av1::RateControl::ConstantQ(80);
    let mut encoder = av1::Encoder::new(cfg).unwrap();
    for i in 0..request.keyint {
        wire.write_all(&0u32.to_le_bytes())?;
        wire.write_all(&i.to_le_bytes())?;
    }
    for i in 0..request.keyint {
        let picture = av1::Frame { y: &[90; 4096], u: &[120; 1024], v: &[145; 1024], y_stride: 64, uv_stride: 32 };
        let packet = encoder.encode(&picture).unwrap();
        wire.write_all(&1u32.to_le_bytes())?;
        wire.write_all(&i.to_le_bytes())?;
        wire.write_all(&(packet.data.len() as u32).to_le_bytes())?;
        wire.write_all(&packet.data)?;
    }
    if receipt {
        wire.write_all(&2u32.to_le_bytes())?;
        wire.write_all(&request.keyint.to_le_bytes())?;
    }
    wire.shutdown(Shutdown::Write)?;
    wire.set_read_timeout(Some(STALL))?;
    Ok((Plan { request, remaining, _grant: None }.start(job), wire))
}

fn prime(hold: &mut Hold<'_>) {
    for _ in 0..2 {
        hold.submit(&Y, &U, &V).unwrap();
        assert!(hold.take_packets().unwrap().is_empty());
    }
}

#[test]
fn fav1_static_delivery_stops_commands_after_one_group_and_closes_retry_on_first_write() -> io::Result<()> {
    let (mut hold, mut wire) = session(true, 8192)?;
    hold.job.ffmpeg = true;
    hold.plan.request.provider = Provider::FfmpegAomRealtime8;
    assert!(hold.no_input_dispatched());
    prime(&mut hold);
    assert!(!hold.no_input_dispatched());
    let mut packets = Vec::new();
    for i in 2..9 {
        hold.repeat_planar(i - 2).unwrap();
        packets.extend(hold.take_packets().unwrap());
    }
    packets.extend(hold.finish().unwrap());
    drop(hold);
    let mut commands = Vec::new();
    wire.read_to_end(&mut commands)?;
    let words: Vec<_> = commands.chunks_exact(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())).collect();
    assert_eq!(commands.len(), 3 * 28);
    assert_eq!(&words[..7], &[0, 0, 4096, 0, 1024, 0, 1024]);
    assert_eq!(&words[7..14], &[1, 0, 4096, 0, 1024, 0, 1024]);
    assert_eq!(&words[14..], &[2, 0, 0, 0, 0, 0, 0]);
    assert_eq!(packets.len(), 9);
    for (i, packet) in packets.iter().enumerate() {
        assert_eq!(packet.data, packets[i % 3].data);
        assert_eq!(packet.pts, i as i64 * 1001);
    }
    Ok(())
}

#[test]
fn only_one_group_crosses_the_wire_and_each_copy_decodes_from_its_key() -> io::Result<()> {
    let (mut hold, mut wire) = session(true, 8192)?;
    prime(&mut hold);
    let mut packets = Vec::new();
    for i in 2..9u64 {
        if i == 4 {
            assert!(!hold.patch_planar(i - 2, [(0, &[]), (0, &[120]), (0, &[])]).unwrap());
            hold.submit(&Y, &U, &V).unwrap();
        } else if i == 5 {
            assert!(hold.patch_planar(i - 2, [(4096, &[]), (1024, &[]), (1024, &[])]).unwrap());
        } else {
            assert!(hold.repeat_planar(i - 2).unwrap());
        }
        packets.extend(hold.take_packets().unwrap());
        assert_eq!(hold.replayed_groups(), Some(((i + 1) as u32 / 3) - 1));
    }
    packets.extend(hold.finish().unwrap());
    drop(hold);
    let mut commands = Vec::new();
    wire.read_to_end(&mut commands)?;
    assert_eq!(commands, (0u32..3).flat_map(u32::to_le_bytes).collect::<Vec<_>>());
    assert_eq!(packets.len(), 9);
    let mut continuous = Decoder::with_threads(1);
    for (group, samples) in packets.chunks_exact(3).enumerate() {
        let mut seek = Decoder::with_threads(1);
        for (i, packet) in samples.iter().enumerate() {
            let time = (group * 3 + i) as i64 * 1001;
            assert_eq!((packet.pts, packet.dts, packet.key), (time, time, i == 0));
            assert_eq!(packet.data, packets[i].data);
            let a = continuous.decode(&packet.data).unwrap();
            let b = seek.decode(&packet.data).unwrap();
            assert_eq!((a.len(), b.len()), (1, 1));
            assert_eq!(a[0].planes, b[0].planes);
        }
    }
    Ok(())
}

#[test]
fn no_replay_after_a_bad_drain_budget_generation_or_late_chroma_edit() -> io::Result<()> {
    for (receipt, remaining) in [(false, 8192), (true, 1)] {
        let (mut hold, _wire) = session(receipt, remaining)?;
        prime(&mut hold);
        assert!(hold.repeat_planar(0).is_err());
        assert!(hold.take_packets().is_err());
        assert!(hold.finish().is_err());
    }
    for stale in [true, false] {
        let (mut hold, _wire) = session(true, 8192)?;
        prime(&mut hold);
        for i in 2..8 {
            hold.repeat_planar(i - 2).unwrap();
            hold.take_packets().unwrap();
        }
        if stale {
            assert!(hold.repeat_planar(4).is_err());
        } else {
            let mut v = V;
            v[1023] += 1;
            assert!(hold.submit(&Y, &U, &v).is_err());
        }
        assert!(hold.repeat_planar(6).is_err());
        assert!(hold.take_packets().is_err());
        assert!(hold.finish().is_err());
    }
    Ok(())
}

#[test]
fn final_prefix_keeps_every_display_tick_and_decodes_from_its_own_key() -> io::Result<()> {
    for frames in [7, 8] {
        let (mut hold, _wire) = session(true, 8192)?;
        hold.plan.request.frames = frames;
        prime(&mut hold);
        let mut packets = Vec::new();
        for i in 2..frames {
            hold.repeat_planar(u64::from(i - 2)).unwrap();
            packets.extend(hold.take_packets().unwrap());
        }
        packets.extend(hold.finish().unwrap());
        assert_eq!(packets.len(), frames as usize);
        assert_eq!(hold.replayed_groups(), Some(1));
        let mut continuous = Decoder::with_threads(1);
        let mut seek = Decoder::with_threads(1);
        for (i, p) in packets.iter().enumerate() {
            let tick = i as i64 * 1001;
            assert_eq!((p.pts, p.dts, p.key), (tick, tick, i % 3 == 0));
            let picture = continuous.decode(&p.data).unwrap();
            assert_eq!(picture.len(), 1);
            if i >= 6 {
                let from_key = seek.decode(&p.data).unwrap();
                assert_eq!(from_key.len(), 1);
                assert_eq!(picture[0].planes, from_key[0].planes);
            }
        }
    }
    Ok(())
}

#[test]
fn a_key_heavy_prefix_can_exceed_the_target_even_when_whole_groups_fit() {
    let request = Request { provider: Provider::SvtAv1P10, width: 64, height: 64, frames: 6, keyint: 3, fps_num: 25, fps_den: 1, target_kbps: 50, threads: 1 };
    let packet = |size, tick| HardwarePacket { data: vec![0; size], pts: tick, dts: tick, key: tick == 0 };
    let seed = [packet(600, 0), packet(50, 1), packet(50, 2)];
    assert!(movie_fits(request, &seed));
    assert!(!movie_fits(Request { frames: 7, ..request }, &seed));
}

#[test]
fn static_reads_reach_the_peer_before_any_release_and_still_require_an_ordered_tail() -> io::Result<()> {
    let request =
        Request { provider: Provider::SvtAv1P10, width: 64, height: 64, frames: 11, keyint: 5, fps_num: 30, fps_den: 1, target_kbps: 1000, threads: 1 };
    for wrong_release in [false, true] {
        let (job, mut wire) = super::super::tests::session(request.keyint)?;
        let mut hold = Plan { request, remaining: 8192, _grant: None }.start(job);
        // Withhold replies until every command has arrived. The final
        // submission must still wait for all imports, packets, END and EOF.
        let peer = std::thread::spawn(move || -> io::Result<()> {
            wire.set_read_timeout(Some(STALL))?;
            let mut commands = [0; 20];
            wire.read_exact(&mut commands)?;
            assert_eq!(commands.as_slice(), (0u32..5).flat_map(u32::to_le_bytes).collect::<Vec<_>>());
            let mut cfg = EncoderConfig::new(64, 64, 30, 1);
            cfg.keyint = 5;
            cfg.rate = av1::RateControl::ConstantQ(80);
            let mut encoder = av1::Encoder::new(cfg).unwrap();
            let picture = av1::Frame { y: &Y, u: &U, v: &V, y_stride: 64, uv_stride: 32 };
            for i in 0u32..5 {
                let index = if wrong_release && i == 3 { 4 } else { i };
                wire.write_all(&0u32.to_le_bytes())?;
                wire.write_all(&index.to_le_bytes())?;
                if index != i {
                    return Ok(());
                }
                let packet = encoder.encode(&picture).unwrap();
                wire.write_all(&1u32.to_le_bytes())?;
                wire.write_all(&i.to_le_bytes())?;
                wire.write_all(&(packet.data.len() as u32).to_le_bytes())?;
                wire.write_all(&packet.data)?;
            }
            wire.write_all(&2u32.to_le_bytes())?;
            wire.write_all(&5u32.to_le_bytes())
        });
        prime(&mut hold);
        for i in 2..4 {
            assert!(hold.repeat_planar(i - 2).unwrap());
            assert!(hold.take_packets().unwrap().is_empty());
        }
        let last = hold.repeat_planar(2);
        peer.join().unwrap()?;
        if wrong_release {
            assert!(last.is_err());
            assert!(hold.take_packets().is_err());
            assert!(hold.finish().is_err());
        } else {
            assert!(last.unwrap());
            let mut packets = hold.take_packets().unwrap();
            for i in 5..11 {
                assert!(hold.repeat_planar(i - 2).unwrap());
                packets.extend(hold.take_packets().unwrap());
            }
            packets.extend(hold.finish().unwrap());
            assert_eq!(packets.len(), 11);
            assert_eq!(packets[10].data, packets[0].data);
            assert!(packets[10].key);
        }
    }
    Ok(())
}

#[test]
fn only_the_last_use_of_each_svt_payload_takes_the_seed_allocation() -> io::Result<()> {
    for frames in [6, 7, 8, 9] {
        let (mut hold, _wire) = session(true, 8192)?;
        hold.plan.request.frames = frames;
        prime(&mut hold);
        assert!(hold.repeat_planar(0).unwrap());
        let original = hold.take_packets().unwrap();
        let storage: Vec<_> = hold.seed.iter().map(|packet| packet.data.as_ptr()).collect();
        let mut replay = Vec::new();
        for i in 3..frames {
            assert!(hold.repeat_planar(u64::from(i - 2)).unwrap());
            replay.extend(hold.take_packets().unwrap());
        }
        replay.extend(hold.finish().unwrap());
        assert_eq!(replay.len(), frames as usize - original.len());
        for (i, packet) in replay.iter().enumerate() {
            let position = i % original.len();
            assert_eq!(packet.data, original[position].data);
            assert_eq!(packet.key, original[position].key);
            assert_eq!(packet.data.as_ptr() == storage[position], i + original.len() >= replay.len());
        }
    }
    Ok(())
}

#[test]
fn clearing_cancellation_cannot_resume_a_frozen_seed_or_publish_its_tail() -> io::Result<()> {
    for at_finish in [false, true] {
        let stop = AtomicBool::new(false);
        let (mut hold, _wire) = stoppable(true, 8192, Some(&stop))?;
        prime(&mut hold);
        if at_finish {
            for i in 2..9 {
                assert!(hold.repeat_planar(i - 2).unwrap());
                if i < 8 {
                    hold.take_packets().unwrap();
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let result = if at_finish { hold.finish() } else { hold.take_packets() };
        assert!(matches!(result, Err(ExportError::Cancelled)));
        stop.store(false, Ordering::Relaxed);
        assert!(!hold.no_input_dispatched());
        assert!(hold.take_packets().is_err());
        assert!(hold.finish().is_err());
    }
    Ok(())
}

#[test]
fn seed_capture_and_the_last_whole_replay_transfer_their_batch_allocations() -> io::Result<()> {
    let (mut hold, _wire) = session(true, 8192)?;
    let batch = vec![HardwarePacket { data: vec![41; 17], key: true, pts: 0, dts: 0 }];
    let original = batch.as_ptr();
    hold.capture(batch).unwrap();
    let out = hold.take_packets().unwrap();
    assert_eq!(out.as_ptr(), original);
    assert_eq!(out, hold.seed);
    assert_ne!(out[0].data.as_ptr(), hold.seed[0].data.as_ptr());

    let (mut hold, _wire) = session(true, 8192)?;
    hold.plan.request.frames = 6;
    prime(&mut hold);
    assert!(hold.repeat_planar(0).unwrap());
    let initial = hold.take_packets().unwrap();
    let seed = hold.seed.as_ptr();
    for i in 3..6 {
        assert!(hold.repeat_planar(i - 2).unwrap());
        if i != 5 {
            assert!(hold.take_packets().unwrap().is_empty());
        }
    }
    let final_group = hold.finish().unwrap();
    assert_eq!(final_group.as_ptr(), seed);
    assert_eq!(initial.len(), final_group.len());
    for (a, b) in initial.iter().zip(final_group) {
        assert_eq!(a.data, b.data);
        assert_eq!(b.pts, a.pts + 3 * hold.job.den);
        assert_eq!(b.dts, b.pts);
    }
    Ok(())
}

#[test]
fn replay_batches_stop_at_window_sync_and_short_tail_without_rounding_the_time_grid() -> io::Result<()> {
    let period = ring::WINDOW + 2;
    for tail in [0, 1, ring::WINDOW, period - 1] {
        let (mut hold, _wire) = session(true, 8192)?;
        hold.plan.request.keyint = period;
        hold.plan.request.frames = 3 * period + tail;
        // Exercise the replay stage after a successful seed, with distinctive
        // payloads to detect accidental moves out of the next prefix.
        hold.job.ended = true;
        hold.submitted = period;
        hold.seed = (0..period).map(|i| {
            let pts = i64::from(i) * hold.job.den;
            HardwarePacket { data: vec![i as u8], key: i == 0, pts, dts: pts }
        }).collect();
        let mut next = period;
        for i in period..hold.plan.request.frames {
            assert!(hold.repeat_planar(u64::from(i - 2)).unwrap());
            let batch = if i + 1 == hold.plan.request.frames { hold.finish().unwrap() } else { hold.take_packets().unwrap() };
            assert!(batch.len() <= ring::WINDOW as usize);
            for (offset, packet) in batch.into_iter().enumerate() {
                assert!(next <= i);
                assert_eq!(packet.data, [u8::try_from(next % period).unwrap()]);
                assert_eq!(packet.key, next.is_multiple_of(period));
                assert!(!packet.key || offset == 0);
                assert_eq!((packet.pts, packet.dts), (i64::from(next) * 1001, i64::from(next) * 1001));
                next += 1;
            }
            assert!(i + 1 - next < ring::WINDOW);
        }
        assert_eq!(next, hold.plan.request.frames);
        assert_eq!(hold.replayed_groups(), Some(2));
    }
    Ok(())
}
