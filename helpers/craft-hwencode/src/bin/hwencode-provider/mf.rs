//! Verify disposable pictures from the retained MF encoder before opening the movie.
//! Never send movie pixels to this second process.
use std::io::Read;

use super::{Result, invalid};

// Distinguish stale luma, swapped planes and a repeated frame across the IDR.
// Stay inside limited range. Leave the remaining pipeline-fill pictures neutral.
const MARKERS: [[u8; 3]; 3] = [[48, 96, 160], [160, 160, 96], [96, 80, 176]];

pub(super) fn paint(bytes: &mut [u8], frame: u64) {
    if frame > MARKERS.len() as u64 {
        return;
    }
    let [luma, u, v] = MARKERS.get(frame as usize).copied().unwrap_or([16, 128, 128]);
    let (y, uv) = bytes.split_at_mut(bytes.len() / 3 * 2);
    y.fill(luma);
    for pair in uv.chunks_exact_mut(2) {
        pair.copy_from_slice(&[u, v]);
    }
}

fn check(mut output: impl Read, picture_len: usize) -> Result<()> {
    // Check each plane independently. Sample across the entire frame, including
    // the last row, while keeping the probe cheap on debug and 4K builds.
    let mut bytes = vec![0; picture_len];
    // Drain the remaining markers even on mismatch so a broken decoder
    // pipe cannot mask the original sample error.
    let mut changed = false;
    for [luma, u, v] in MARKERS {
        output.read_exact(&mut bytes)?;
        let (y, uv) = bytes.split_at(picture_len / 3 * 2);
        for (plane, stride, expected) in [(y, 1, luma), (uv, 2, u), (&uv[1..], 2, v)] {
            let samples = plane.iter().step_by(stride * 31);
            let count = samples.len();
            let error: usize = samples.map(|&code| usize::from(code.abs_diff(expected))).sum();
            changed |= error > 12 * count;
        }
    }
    if changed {
        return Err(invalid("D3D11 probe changed picture order or NV12 samples"));
    }
    if output.read(&mut [0])? != 0 {
        return Err(invalid("extra D3D11 probe output"));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn verify(mut command: std::process::Command, plan: &super::Open, packets: Vec<u8>, by: std::time::Instant) -> Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    // No upload or automatic filter can turn a software decode into proof.
    command.args(["-nostdin", "-v", "quiet", "-nostats", "-xerror", "-noauto_conversion_filters", "-filter_threads", "1"]);
    command.args(["-hwaccel", "d3d11va", "-hwaccel_output_format", "d3d11", "-threads:v", "1", "-err_detect", "explode"]);
    command.args(["-protocol_whitelist", "pipe", "-f", plan.codec_name(), "-c:v", plan.codec_name(), "-i", "pipe:0"]);
    command.args(["-map", "0:v:0", "-fps_mode", "passthrough", "-vf", "hwdownload,format=nv12"]);
    command.args(["-c:v", "rawvideo", "-threads:v", "1", "-pix_fmt", "nv12", "-f", "rawvideo", "pipe:1"]);
    let mut child = super::encoder::Guard(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?);
    let mut input = child.0.stdin.take().ok_or_else(|| invalid("missing D3D11 probe input"))?;
    let output = child.0.stdout.take().ok_or_else(|| invalid("missing D3D11 probe output"))?;
    let len = plan.picture_len() as usize;
    let writer = thread::Builder::new().spawn(move || input.write_all(&packets))?;
    let reader = thread::Builder::new().spawn(move || check(output, len))?;
    // Share the existing open deadline and kill the child on any early return.
    loop {
        if Instant::now() >= by {
            return Err(invalid("D3D11 probe timed out"));
        }
        if let Some(status) = child.0.try_wait()? {
            if !status.success() {
                return Err(invalid("D3D11 probe decoder failed"));
            }
            if writer.is_finished() && reader.is_finished() {
                writer.join().map_err(|_| invalid("D3D11 probe writer lost"))??;
                return reader.join().map_err(|_| invalid("D3D11 probe reader lost"))?;
            }
        }
        thread::sleep(Duration::from_millis(4));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossy_round_trip_must_keep_three_distinct_pictures_and_chroma_order() {
        let len = 128 * 128 * 3 / 2;
        let mut frames = vec![0; len * MARKERS.len()];
        for (i, frame) in frames.chunks_exact_mut(len).enumerate() {
            paint(frame, i as u64);
            for code in frame {
                *code += 3;
            }
        }
        assert!(check(&frames[..], len).is_ok());
        assert!(check(&frames[..frames.len() - 1], len).is_err());
        let mut wrong = frames.clone();
        wrong.push(0);
        assert!(check(&wrong[..], len).is_err());
        wrong.copy_within(0..len, len);
        assert!(check(&wrong[..frames.len()], len).is_err());
        for pair in frames[len * 2 / 3..len].chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
        assert!(check(&frames[..], len).is_err());
    }
}
