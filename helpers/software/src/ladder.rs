//! Experimental Linux AV1 delivery from an immutable, full-size BT.709
//! limited-range I420 file. Each change starts a new coded video sequence.
//! Never feed these packets to a muxer that requires a fixed sequence header.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicBool;

use crate::{DrainReceipt, I420, Install, Picture, Provider, Request, invalid, process, provider, ring};

const FULL: u8 = 8;
const MAX_RUNS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Uniform,
    Adaptive,
}

/// Requested scale only. A completed drain does not prove a decoder used it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub start: u32,
    pub frames: u32,
    pub denominator: u8,
}

// AV1 super-resolution reduces horizontal detail. Protect even a small
// vertical stroke or a chroma-only edge. Dense low-contrast texture also
// stays full width. Integer thresholds are trial heuristics, not VMAF.
fn plane_limit(bytes: &[u8], width: usize) -> u8 {
    let mut energy = 0u64;
    let mut peak = 0;
    for row in bytes.chunks_exact(width) {
        for pair in row.windows(2) {
            let delta = pair[0].abs_diff(pair[1]);
            if delta >= 16 {
                return FULL;
            }
            peak = peak.max(delta);
            energy += u64::from(delta).pow(2);
        }
    }
    let samples = (bytes.len() - bytes.len() / width) as u64;
    if energy > 9 * samples {
        FULL
    } else if peak >= 8 || energy > 2 * samples {
        10
    } else {
        12
    }
}

fn limit(frame: &I420, width: usize) -> u8 {
    let mut denom = plane_limit(&frame.y, width);
    for plane in [&frame.u, &frame.v] {
        if denom == FULL {
            break;
        }
        denom = denom.min(plane_limit(plane, width / 2));
    }
    denom
}

// A same-scene scale change can visibly pulse. Only a substantial change
// across most of the image at a GOP boundary can split a decision.
fn cut(previous: &[u8], next: &[u8]) -> bool {
    let changed = previous.iter().zip(next).filter(|(a, b)| a.abs_diff(**b) >= 32).count();
    changed > next.len() / 2
}

fn read_picture(input: &mut impl Read, frame: &mut I420) -> io::Result<()> {
    input.read_exact(&mut frame.y)?;
    input.read_exact(&mut frame.u)?;
    input.read_exact(&mut frame.v)
}

fn append(runs: &mut Vec<Run>, scene: Run) -> io::Result<()> {
    if let Some(last) = runs.last_mut().filter(|last| last.denominator == scene.denominator) {
        last.frames += scene.frames;
    } else {
        if runs.len() >= MAX_RUNS {
            return Err(invalid("too many resolution changes for the AV1 trial"));
        }
        runs.push(scene);
    }
    Ok(())
}

fn plan(input: &mut impl Read, request: Request, cancel: &AtomicBool) -> io::Result<Vec<Run>> {
    let mut slots = ring::Slots::reusable(request, 32 << 20)?;
    let mut frame = slots.free.pop_front().ok_or_else(|| invalid("missing analysis frame"))?;
    let mut previous = slots.free.pop_front().unwrap_or_default().y;
    let mut runs = Vec::new();
    let mut scene = Run { start: 0, frames: 0, denominator: 12 };
    for index in 0..request.frames {
        process::check_cancel(cancel)?;
        read_picture(input, &mut frame)?;
        if index != 0 && index.is_multiple_of(request.keyint) && cut(&previous, &frame.y) {
            append(&mut runs, scene)?;
            scene = Run { start: index, frames: 0, denominator: 12 };
        }
        if scene.denominator != FULL {
            scene.denominator = scene.denominator.min(limit(&frame, request.width as usize));
        }
        scene.frames += 1;
        std::mem::swap(&mut frame.y, &mut previous);
    }
    append(&mut runs, scene)?;
    Ok(runs)
}

fn ivf_header(output: &mut impl Write, request: Request) -> io::Result<()> {
    output.write_all(b"DKIF\0\0\x20\0AV01")?;
    output.write_all(&(request.width as u16).to_le_bytes())?;
    output.write_all(&(request.height as u16).to_le_bytes())?;
    for n in [request.fps_num, request.fps_den, request.frames, 0] {
        output.write_all(&n.to_le_bytes())?;
    }
    Ok(())
}

/// Write a provisional, video-only IVF stream. The caller must discard the
/// entire stream on error. Do not publish until the output has flushed.
pub fn encode(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancel: &AtomicBool,
    policy: Policy,
    input: &mut File,
    output: &mut impl Write,
) -> io::Result<Vec<Run>> {
    request.validate()?;
    if request.provider != Provider::AomAv1Good6 {
        return Err(invalid("AV1 resolution trial requires the good6 recipe"));
    }
    let metadata = input.metadata()?;
    let expected = u64::from(request.width) * u64::from(request.height) * 3 / 2 * u64::from(request.frames);
    if !metadata.is_file() || metadata.len() != expected {
        return Err(invalid("expected exactly the requested number of I420 pictures"));
    }
    let stamp = |m: &std::fs::Metadata| (m.len(), m.ctime(), m.ctime_nsec(), m.mtime(), m.mtime_nsec());
    process::check_cancel(cancel)?;
    let binary = provider::pinned(request.provider, &install, sha256)?;
    input.rewind()?;
    let runs = match policy {
        Policy::Uniform => vec![Run { start: 0, frames: request.frames, denominator: FULL }],
        Policy::Adaptive => plan(input, request, cancel)?,
    };
    input.rewind()?;
    ivf_header(output, request)?;
    for run in &runs {
        process::check_cancel(cancel)?;
        // Both recipes use the same pinned aomenc. Keep the requested
        // denominator in the receipt as well as in the process arguments.
        let provider = if run.denominator == FULL { request.provider } else { Provider::AomAv1Superres(run.denominator) };
        let local = Request { provider, frames: run.frames, ..request };
        local.validate()?;
        let slots = ring::Slots::reusable(local, 32 << 20)?;
        let mut receipt = DrainReceipt::new(local, install.expected_sha256, slots.usage);
        process::stream(
            &binary,
            &mut receipt,
            cancel,
            slots.free,
            |index, frame| {
                read_picture(input, frame)?;
                frame.pts = u64::from(index) * u64::from(request.fps_den);
                Ok(())
            },
            |packet| {
                // The parser already checked the local grid, sequence OBU
                // and shown-frame count. IVF timestamps are frame ordinals.
                if packet.index == 0 && packet.picture != Picture::Av1ShownKey {
                    return Err(invalid("AV1 resolution change without a shown key"));
                }
                let ordinal = u64::from(run.start) + u64::from(packet.index);
                output.write_all(&(packet.bytes.len() as u32).to_le_bytes())?;
                output.write_all(&ordinal.to_le_bytes())?;
                output.write_all(&packet.bytes)
            },
        )?;
    }
    process::check_cancel(cancel)?;
    if stamp(&input.metadata()?) != stamp(&metadata) {
        return Err(invalid("I420 input changed during the AV1 resolution trial"));
    }
    output.flush()?;
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(frames: &[(u8, bool)]) -> Vec<Run> {
        let request = Request {
            provider: Provider::AomAv1Good6,
            width: 64,
            height: 64,
            fps_num: 30000,
            fps_den: 1001,
            frames: frames.len() as u32,
            target_kbps: 1000,
            keyint: 2,
            threads: 1,
        };
        // Original in-memory chart. A one-sample chroma mark can be
        // invisible to a luma-only or subsampled classifier.
        let mut bytes = Vec::new();
        for &(y, mark) in frames {
            bytes.extend([y; 4096]);
            bytes.extend([128; 2048]);
            if mark {
                *bytes.last_mut().unwrap() = 192;
            }
        }
        plan(&mut bytes.as_slice(), request, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn a_late_chroma_stroke_protects_the_whole_uncut_scene() {
        let soft = (48, false);
        let mark = (48, true);
        let runs = schedule(&[soft, soft, soft, mark]);
        assert_eq!(runs, [Run { start: 0, frames: 4, denominator: FULL }]);
    }

    #[test]
    fn changes_wait_for_aligned_cuts_and_the_final_singleton_keeps_its_own_scale() {
        let soft = (48, false);
        let bright = (192, false);
        let text = (192, true);
        let runs = schedule(&[soft, soft, bright, text, soft]);
        assert_eq!(runs.len(), 3);
        assert!(runs[0].denominator > FULL && runs[2].denominator > FULL);
        assert_eq!(runs[1], Run { start: 2, frames: 2, denominator: FULL });
        assert_eq!((runs[2].start, runs[2].frames), (4, 1));
        // A cut *inside* a group cannot trigger a restart. A second
        // aligned cut to the same scale needs no extra encoder.
        assert_eq!(schedule(&[soft, text, bright, bright]).len(), 1);
        assert_eq!(schedule(&[soft, soft, bright, bright]).len(), 1);
    }

    #[test]
    fn dense_texture_and_an_isolated_edge_use_different_guards() {
        let smooth = [100; 64];
        let mut ramp = smooth;
        ramp[32..].fill(110);
        let texture = [100, 104].repeat(32);
        assert!(plane_limit(&smooth, 64) > plane_limit(&ramp, 64));
        assert!(plane_limit(&ramp, 64) > plane_limit(&texture, 64));
        assert_eq!(plane_limit(&texture, 64), FULL);
    }
}
