//! Offline paired quality check for one Intel trial at matched video bytes.
//! See docs/tessera/intel-low-power.md for the measurement protocol.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{self, Read};
use std::process::ExitCode;

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

struct Pair {
    width: u32,
    height: u32,
    depth: u32,
    frames: u32,
    base_bytes: u64,
    trial_bytes: u64,
}

impl Pair {
    fn validate(&self) -> io::Result<usize> {
        if !(128..=4096).contains(&self.width)
            || !(128..=2160).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || !matches!(self.depth, 8 | 10)
            || self.frames == 0
        {
            return Err(invalid("expected nonempty, even 8/10-bit 4:2:0 within the provider limits"));
        }
        if self.base_bytes == 0 || u128::from(self.trial_bytes.abs_diff(self.base_bytes)) * 100 > u128::from(self.base_bytes) {
            return Err(invalid("video sample payloads must match within 1%"));
        }
        Ok((self.width * self.height) as usize)
    }
}

// The peak and sample count cancel for matched planes. If the baseline was
// lossless, any added error fails. Two lossless planes count as a tie.
fn loss([base, trial]: [u128; 2]) -> f64 {
    if base == trial { 0.0 } else { 10.0 * (trial as f64 / base as f64).log10() }
}

fn errors(data: &[Vec<u8>; 3], depth: u32) -> io::Result<[u64; 2]> {
    let mut sse = [0u64; 2];
    let step = if depth == 8 { 1 } else { 2 };
    for i in (0..data[0].len()).step_by(step) {
        let [source, base, trial] = data.each_ref().map(|b| if depth == 8 { u16::from(b[i]) } else { u16::from_le_bytes([b[i], b[i + 1]]) });
        if depth == 10 && (source | base | trial) > 1023 {
            return Err(invalid("expected low-aligned 10-bit samples"));
        }
        for (sum, sample) in sse.iter_mut().zip([base, trial]) {
            *sum += u64::from(source.abs_diff(sample)).pow(2);
        }
    }
    Ok(sse)
}

fn compare(pair: &Pair, mut streams: [impl Read; 3]) -> io::Result<()> {
    let pixels = pair.validate()?;
    let bytes = if pair.depth == 10 { 2 } else { 1 };
    let mut buffers = [(); 3].map(|_| Vec::with_capacity(16 * 1024));
    let mut pooled = [[0u128; 2]; 3];
    for frame in 0..pair.frames {
        for (plane, total) in pooled.iter_mut().enumerate() {
            let mut left = pixels * bytes / if plane == 0 { 1 } else { 4 };
            let mut current = [0u128; 2];
            while left > 0 {
                let n = left.min(16 * 1024);
                for (buffer, stream) in buffers.iter_mut().zip(&mut streams) {
                    buffer.resize(n, 0);
                    stream.read_exact(buffer)?;
                }
                for (sum, chunk) in current.iter_mut().zip(errors(&buffers, pair.depth)?) {
                    *sum += u128::from(chunk);
                }
                left -= n;
            }
            let drop = loss(current);
            if drop > 1.0 {
                return Err(invalid(&format!("frame {frame} plane {} lost {drop:.3} dB", ["Y", "U", "V"][plane])));
            }
            for (sum, error) in total.iter_mut().zip(current) {
                *sum += error;
            }
        }
    }
    for stream in &mut streams {
        if stream.read(&mut [0])? != 0 {
            return Err(invalid("extra decoded data"));
        }
    }
    let drops = pooled.map(loss);
    if drops.iter().any(|&drop| drop > 0.25) {
        return Err(invalid(&format!("pooled Y/U/V loss exceeds 0.25 dB: {drops:.3?}")));
    }
    println!("Matched-payload check passed. Pooled Y/U/V PSNR loss in dB {drops:.3?}");
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [width, height, depth, frames, base, trial, source, ordinary, low_power] = args.as_slice() else {
        return Err("expected WIDTH HEIGHT DEPTH FRAMES BASE_VIDEO_BYTES TRIAL_VIDEO_BYTES SOURCE.yuv BASE.yuv TRIAL.yuv".into());
    };
    let pair = Pair {
        width: width.to_string_lossy().parse()?,
        height: height.to_string_lossy().parse()?,
        depth: depth.to_string_lossy().parse()?,
        frames: frames.to_string_lossy().parse()?,
        base_bytes: base.to_string_lossy().parse()?,
        trial_bytes: trial.to_string_lossy().parse()?,
    };
    compare(&pair, [File::open(source)?, File::open(ordinary)?, File::open(low_power)?])?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Trial rejected. {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(depth: u32) -> Pair {
        Pair { width: 128, height: 128, depth, frames: 3, base_bytes: 10_000, trial_bytes: 10_050 }
    }

    const SAMPLES: usize = 128 * 128 * 3 / 2 * 3;

    #[test]
    fn a_last_frame_chroma_cliff_cannot_hide_behind_better_earlier_frames() {
        let src = vec![90u8; SAMPLES];
        let base = vec![100u8; SAMPLES];
        let mut trial = src.clone();
        let last_v = SAMPLES - 64 * 64;
        trial[last_v..].fill(102);
        assert!(loss([3 * 10 * 10, 12 * 12]) < 0.);
        let err = compare(&pair(8), [&src[..], &base, &trial]).unwrap_err();
        assert!(err.to_string().contains("frame 2 plane V"));
    }

    #[test]
    fn pooled_loss_catches_small_sustained_drops_and_rejects_unequal_payloads() {
        let src = vec![90u8; SAMPLES];
        let base = vec![110u8; SAMPLES];
        let trial = vec![111u8; SAMPLES];
        let mut p = pair(8);
        assert!(compare(&p, [&src[..], &base, &trial]).unwrap_err().to_string().contains("pooled"));
        assert!(compare(&p, [&src[..], &trial, &base]).is_ok());
        for n in [0, 9800, 10200, u64::MAX] {
            p.trial_bytes = n;
            assert!(compare(&p, [&src[..], &trial, &base]).is_err());
        }
    }

    #[test]
    fn main10_compares_low_bits_and_requires_exact_valid_planes() {
        let src = 512u16.to_le_bytes().repeat(SAMPLES);
        let mut trial = src.clone();
        let p = pair(10);
        assert!(compare(&p, [&src[..], &src, &trial]).is_ok());
        trial[0] += 1;
        assert!(compare(&p, [&src[..], &src, &trial]).is_err());
        trial[1] = 4;
        assert!(compare(&p, [&src[..], &trial, &src]).is_err());
        assert!(compare(&p, [&src[..], &src, &src[1..]]).is_err());
        trial = src.clone();
        trial.push(0);
        assert!(compare(&p, [&src[..], &src, &trial]).is_err());
    }
}
