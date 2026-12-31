//! Verify disposable pictures from the retained MF encoder before opening the movie.
//! Never send movie pixels to this second process.
use std::io::Read;

use super::{Result, invalid};

// Distinguish stale luma, swapped planes and a repeated frame across the IDR.
// Stay inside limited range. Leave the remaining pipeline-fill pictures neutral.
const MARKERS: [[u8; 3]; 3] = [[48, 96, 160], [160, 160, 96], [96, 80, 176]];

// A ramp gives the encoder a predictable intermediate picture. The two
// middle markers are separated by more than twice the luma tolerance.
const RAMP: [[u8; 3]; 4] = [[48, 96, 160], [88, 116, 140], [128, 136, 120], [168, 156, 100]];

fn markers(reorder: bool) -> &'static [[u8; 3]] {
    if reorder { &RAMP } else { &MARKERS }
}

pub(super) fn paint(bytes: &mut [u8], frame: u64, reorder: bool) {
    let markers = markers(reorder);
    if frame > markers.len() as u64 {
        return;
    }
    let [luma, u, v] = markers.get(frame as usize).copied().unwrap_or([16, 128, 128]);
    let (y, uv) = bytes.split_at_mut(bytes.len() / 3 * 2);
    y.fill(luma);
    for pair in uv.as_chunks_mut::<2>().0.iter_mut() {
        pair.copy_from_slice(&[u, v]);
    }
}

// Round up to even NV12 dimensions. Scaling applies only to disposable
// constant-colour markers. Full size and depth still come from the SPS.
pub(super) fn readback(width: u32, height: u32) -> [u32; 2] {
    [width, height].map(|n| n.div_ceil(8) * 2)
}

fn check(mut output: impl Read, picture_len: usize, compact: bool, reorder: bool) -> Result<()> {
    // Check every downloaded code after GPU scaling. The full-size
    // control samples every 31st code across each plane.
    let step = if compact { 1 } else { 31 };
    let mut bytes = vec![0; picture_len];
    // Drain the remaining markers even on mismatch so a broken decoder
    // pipe cannot mask the original sample error.
    let mut changed = false;
    for &[luma, u, v] in markers(reorder) {
        output.read_exact(&mut bytes)?;
        let (y, uv) = bytes.split_at(picture_len / 3 * 2);
        for (plane, stride, expected) in [(y, 1, luma), (uv, 2, u), (&uv[1..], 2, v)] {
            let samples = plane.iter().step_by(stride * step);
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
pub(super) fn verify(
    mut command: std::process::Command,
    plan: &super::Open,
    packets: Vec<u8>,
    compact: bool,
    reorder: bool,
    by: std::time::Instant,
) -> Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    // No upload or automatic filter can turn a software decode into proof.
    command.args(["-nostdin", "-v", "quiet", "-nostats", "-xerror", "-noauto_conversion_filters", "-filter_threads", "1"]);
    command.args(["-hwaccel", "d3d11va", "-hwaccel_output_format", "d3d11", "-threads:v", "1", "-err_detect", "explode"]);
    command.args(["-protocol_whitelist", "pipe", "-f", plan.codec_name(), "-c:v", plan.codec_name(), "-i", "pipe:0"]);
    let (filter, len) = if compact {
        let [w, h] = readback(plan.width, plan.height);
        (format!("scale_d3d11={w}:{h},hwdownload,format=nv12"), (w * h * 3 / 2) as usize)
    } else {
        ("hwdownload,format=nv12".to_owned(), plan.picture_len() as usize)
    };
    command.args(["-map", "0:v:0", "-fps_mode", "passthrough", "-vf", &filter]);
    command.args(["-c:v", "rawvideo", "-threads:v", "1", "-pix_fmt", "nv12", "-f", "rawvideo", "pipe:1"]);
    let mut child = super::encoder::Guard(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?);
    let mut input = child.0.stdin.take().ok_or_else(|| invalid("missing D3D11 probe input"))?;
    let output = child.0.stdout.take().ok_or_else(|| invalid("missing D3D11 probe output"))?;
    let writer = thread::Builder::new().spawn(move || input.write_all(&packets))?;
    let reader = thread::Builder::new().spawn(move || check(output, len, compact, reorder))?;
    // Share the existing open deadline and kill the child on any early return.
    loop {
        if Instant::now() >= by {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "D3D11 probe timed out"));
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
    fn compact_readback_stays_even_and_checks_the_reduced_extent() {
        for [width, height] in [[128, 128], [1918, 1078], [1920, 1080], [3840, 2160], [4096, 2160]] {
            let [w, h] = readback(width, height);
            assert!(w.is_multiple_of(2) && h.is_multiple_of(2));
            assert!(w * 4 >= width && h * 4 >= height && w * h * 10 < width * height);
            let len = (w * h * 3 / 2) as usize;
            let mut frames = vec![0; len * MARKERS.len()];
            for (i, frame) in frames.chunks_exact_mut(len).enumerate() {
                paint(frame, i as u64, false);
            }
            assert!(check(&frames[..], len, true, false).is_ok());
            assert!(check(&frames[..], len + 2, true, false).is_err());
            frames[len..len + len / 2].fill(16);
            assert!(check(&frames[..], len, true, false).is_err());
        }
    }

    #[test]
    fn reordered_probe_requires_display_order_through_the_second_idr() {
        let mut pictures = [[0; 384]; 4];
        for (i, frame) in pictures.iter_mut().enumerate() {
            paint(frame, i as u64, true);
        }
        assert!(check(pictures.as_flattened(), 384, false, true).is_ok());
        assert!(check(pictures[..3].as_flattened(), 384, false, true).is_err());
        pictures.swap(1, 2);
        assert!(check(pictures.as_flattened(), 384, false, true).is_err());
    }

    #[test]
    fn lossy_round_trip_must_keep_three_distinct_pictures_and_chroma_order() {
        let len = 128 * 128 * 3 / 2;
        let mut frames = vec![0; len * MARKERS.len()];
        for (i, frame) in frames.chunks_exact_mut(len).enumerate() {
            paint(frame, i as u64, false);
            for code in frame {
                *code += 3;
            }
        }
        assert!(check(&frames[..], len, false, false).is_ok());
        assert!(check(&frames[..frames.len() - 1], len, false, false).is_err());
        let mut wrong = frames.clone();
        wrong.push(0);
        assert!(check(&wrong[..], len, false, false).is_err());
        wrong.copy_within(0..len, len);
        assert!(check(&wrong[..frames.len()], len, false, false).is_err());
        for pair in frames[len * 2 / 3..len].as_chunks_mut::<2>().0.iter_mut() {
            pair.swap(0, 1);
        }
        assert!(check(&frames[..], len, false, false).is_err());
    }
}
