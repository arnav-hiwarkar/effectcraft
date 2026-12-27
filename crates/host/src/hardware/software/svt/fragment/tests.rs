use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use craft_video::av1;
use effectcraft_export::{ExportError, HardwareJob};

use super::super::tests::{session, session_with_stop};
use super::super::{Job, STALL};

fn pair(job: &mut Job<'_>, wire: &mut UnixStream) -> io::Result<()> {
    wire.set_read_timeout(Some(STALL))?;
    for color in [32, 190] {
        job.submit(&[color; 4096], &[128; 1024], &[128; 1024]).unwrap();
    }
    wire.read_exact(&mut [0; 8])
}

// Prime read-ahead explicitly so no assertion depends on socket coalescing.
fn prefix(job: &mut Job<'_>, wire: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    wire.write_all(bytes)?;
    assert!(!job.peer.wire.fill_buf()?.is_empty());
    assert!(job.take_packets().unwrap().is_empty());
    Ok(())
}

fn key() -> Vec<u8> {
    let mut encoder = av1::Encoder::new(av1::EncoderConfig::new(64, 64, 30, 1)).unwrap();
    let frame = av1::Frame { y: &[32; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
    encoder.encode(&frame).unwrap().data
}

fn packet(sample: &[u8]) -> Vec<u8> {
    let mut bytes: Vec<_> = [1, 0, sample.len() as u32 + 2].into_iter().flat_map(u32::to_le_bytes).collect();
    bytes.extend([0x12, 0]);
    bytes.extend_from_slice(sample);
    bytes
}

#[test]
fn collects_split_words_delimiter_and_body_before_the_next_credit_wait() -> io::Result<()> {
    let sample = key();
    let bytes = packet(&sample);
    for at in [1, 7, 8, 11, 12, 13, bytes.len() - 1] {
        let (mut job, mut wire) = session(3)?;
        pair(&mut job, &mut wire)?;
        prefix(&mut job, &mut wire, &[0; 8])?;
        prefix(&mut job, &mut wire, &bytes[..at])?;
        // No tail yet. Reusing released slot zero must leave the partial
        // output for frame zero intact and consume only one command.
        assert!(job.repeat_planar(0).unwrap());
        let mut command = [0; 4];
        wire.read_exact(&mut command)?;
        assert_eq!(u32::from_le_bytes(command), 2);
        assert!(job.take_packets().unwrap().is_empty());
        wire.write_all(&bytes[at..])?;
        let packets = job.take_packets().unwrap();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].data, sample);
        assert!(job.take_packets().unwrap().is_empty());
    }
    Ok(())
}

#[test]
fn split_release_holds_slot_until_last_byte_and_cancellation_is_terminal() -> io::Result<()> {
    for cancel in [false, true] {
        let stop = AtomicBool::new(false);
        let (mut job, mut wire) = session_with_stop(3, Some(&stop))?;
        pair(&mut job, &mut wire)?;
        prefix(&mut job, &mut wire, &[0; 7])?;
        assert!(job.ring.full());
        if cancel {
            stop.store(true, Ordering::Relaxed);
            assert!(matches!(job.take_packets(), Err(ExportError::Cancelled)));
            assert!(job.repeat_planar(0).is_err());
            assert!(job.finish().is_err());
        } else {
            wire.write_all(&[0])?;
            assert!(job.patch_planar(0, [(0, &[42]), (0, &[]), (0, &[])]).unwrap());
            wire.read_exact(&mut [0; 4])?;
        }
        let mut slots = [0; 12288];
        job.ring.file.read_exact_at(&mut slots, 0)?;
        assert_eq!(slots[0], if cancel { 32 } else { 42 });
        assert!(slots[6144..10240].iter().all(|&x| x == 190));
        assert!(!job.no_input_dispatched());
    }
    Ok(())
}

#[test]
fn later_dispatch_cannot_validate_an_unsolicited_release_prefix() -> io::Result<()> {
    let (mut job, mut wire) = session(3)?;
    pair(&mut job, &mut wire)?;
    for ordinal in 0u32..2 {
        let mut ack = [0; 8];
        ack[4..].copy_from_slice(&ordinal.to_le_bytes());
        prefix(&mut job, &mut wire, &ack)?;
    }
    prefix(&mut job, &mut wire, &[0; 4])?;
    assert!(job.repeat_planar(0).unwrap());
    wire.write_all(&2u32.to_le_bytes())?;
    assert!(job.take_packets().is_err());
    assert!(job.finish().is_err());
    Ok(())
}

#[test]
fn drain_cannot_renew_the_deadline_on_a_split_payload() -> io::Result<()> {
    let sample = key();
    let bytes = packet(&sample);
    for expired in [false, true] {
        let (mut job, mut wire) = session(1)?;
        job.submit(&[32; 4096], &[128; 1024], &[128; 1024]).unwrap();
        wire.read_exact(&mut [0; 4])?;
        prefix(&mut job, &mut wire, &[0; 8])?;
        prefix(&mut job, &mut wire, &bytes[..13])?;
        if expired {
            job.fragment.as_mut().unwrap().by = Instant::now();
        }
        wire.write_all(&bytes[13..])?;
        wire.write_all(&2u32.to_le_bytes())?;
        wire.write_all(&1u32.to_le_bytes())?;
        drop(wire);
        if expired {
            assert!(job.finish().is_err());
        } else {
            let packets = job.finish().unwrap();
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].data, sample);
        }
        assert!(job.take_packets().is_err());
    }
    Ok(())
}

#[test]
fn collection_observes_cancellation_even_without_read_ahead() -> io::Result<()> {
    let stop = AtomicBool::new(false);
    let (mut job, mut wire) = session_with_stop(3, Some(&stop))?;
    pair(&mut job, &mut wire)?;
    stop.store(true, Ordering::Relaxed);
    assert!(matches!(job.take_packets(), Err(ExportError::Cancelled)));
    assert!(!job.no_input_dispatched());
    assert!(job.repeat_planar(0).is_err());
    Ok(())
}

#[test]
fn budget_exhaustion_preserves_payload_and_deadline_for_a_credit_wait() -> io::Result<()> {
    let (mut job, mut wire) = session(4)?;
    pair(&mut job, &mut wire)?;
    prefix(&mut job, &mut wire, &[0; 8])?;
    let sample = key();
    let bytes = packet(&sample);
    wire.write_all(&bytes)?;
    let mut reply = super::Fragment::new(&job.ring, super::super::MAX_PACKET);
    let by = reply.by;
    let mut budget = 13;
    assert!(!reply.poll(&mut job.peer, &job.ring, &mut budget)?);
    assert_eq!(budget, 0);
    assert_eq!(reply.by, by);
    job.fragment = Some(reply);
    // Fill slot zero. The next send needs the packet tail and release 1.
    assert!(job.repeat_planar(0).unwrap());
    wire.write_all(&[0, 0, 0, 0, 1, 0, 0, 0])?;
    // Exercise the actual blocking credit path on a fourth input.
    assert!(job.repeat_planar(1).unwrap());
    let packets = job.take_packets().unwrap();
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].data, sample);
    Ok(())
}

#[test]
fn seed_limit_counts_pending_packets_and_allows_only_a_real_wire_delimiter() -> io::Result<()> {
    let sample = key();
    let wrapped = packet(&sample);
    for split in [false, true] {
        let (mut job, mut wire) = session(2)?;
        pair(&mut job, &mut wire)?;
        job.seed_room = Some(sample.len() + 3);
        for i in 0u32..2 {
            let mut release = [0; 8];
            release[4..].copy_from_slice(&i.to_le_bytes());
            prefix(&mut job, &mut wire, &release)?;
        }
        // Only three payload bytes remain after this first packet. Its
        // delimiter must not be debited. Keep the packet queued in Job.
        if split {
            prefix(&mut job, &mut wire, &wrapped[..13])?;
            wire.write_all(&wrapped[13..])?;
        } else {
            wire.write_all(&wrapped)?;
        }
        job.event(false)?;
        assert_eq!(job.packet_room(), Some(3));
        assert_eq!(job.ready[0].data, sample);

        // A claimed fifth byte is possible only with the two-byte
        // delimiter. Fail after the real prefix, before waiting for a body.
        let mut excess: Vec<_> = [1u32, 1, 5].into_iter().flat_map(u32::to_le_bytes).collect();
        excess.extend([0x32, 0x01]);
        if split {
            wire.write_all(&excess[..13])?;
            assert!(!job.peer.wire.fill_buf()?.is_empty());
            job.collect_svt()?;
            wire.write_all(&excess[13..])?;
        } else {
            wire.write_all(&excess)?;
        }
        wire.write_all(&[77, 78, 79])?;
        drop(wire);
        assert_eq!(job.event(false).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut unread = [0; 3];
        job.peer.exact(&mut unread, Instant::now() + STALL)?;
        assert_eq!(unread, [77, 78, 79]);
    }
    Ok(())
}

#[test]
fn oversized_fragment_is_refused_from_its_length_without_waiting_for_the_body() -> io::Result<()> {
    let (mut job, mut wire) = session(2)?;
    pair(&mut job, &mut wire)?;
    job.seed_room = Some(4);
    prefix(&mut job, &mut wire, &[0; 8])?;
    let header: Vec<_> = [1u32, 0, 7].into_iter().flat_map(u32::to_le_bytes).collect();
    wire.write_all(&header)?;
    assert!(!job.peer.wire.fill_buf()?.is_empty());
    assert!(job.take_packets().is_err());
    assert!(job.finish().is_err());
    Ok(())
}

#[test]
fn exact_seed_fit_handles_raw_and_split_delimited_packets_in_the_same_batch() -> io::Result<()> {
    let sample = key();
    let wrapped = packet(&sample);
    let (mut job, mut wire) = session(2)?;
    pair(&mut job, &mut wire)?;
    job.seed_room = Some(2 * sample.len());
    for i in 0u32..2 {
        let mut release = [0; 8];
        release[4..].copy_from_slice(&i.to_le_bytes());
        prefix(&mut job, &mut wire, &release)?;
    }
    prefix(&mut job, &mut wire, &wrapped[..13])?;
    wire.write_all(&wrapped[13..])?;
    job.event(false)?;
    let header: Vec<_> = [1, 1, sample.len() as u32].into_iter().flat_map(u32::to_le_bytes).collect();
    wire.write_all(&header)?;
    wire.write_all(&sample)?;
    job.event(false)?;
    assert_eq!(job.packet_room(), Some(0));
    assert_eq!(job.ready[0].data, job.ready[1].data);
    Ok(())
}
