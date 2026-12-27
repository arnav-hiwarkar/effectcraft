//! Explicit offline path. Never infer reordering from a packet that failed
//! strict admission, or treat a parsed stream as a live capability.
use std::io::{self, BufRead};

use effectcraft_export::{HardwareCodec, HardwareRequest, ReorderedAv1};
use effectcraft_software::{Av1Grid, Picture, read_reordered_ivf};

/// Keep a complete key plus two 16-frame groups, and probe a second
/// key when the movie has one. The live low-delay trial stays separate.
pub fn reordered_av1_trial(movie: HardwareRequest) -> Result<HardwareRequest, String> {
    if movie.codec != HardwareCodec::Av1 || movie.frames < 33 || !(33..=100_000).contains(&movie.keyint) || movie.rate.contains(&0) {
        return Err("reordered AV1 needs a key and two complete 16-frame groups".into());
    }
    if movie.frames <= u64::from(movie.keyint) {
        return Ok(HardwareRequest { frames: movie.frames.min(65), ..movie });
    }
    let keyint = movie.keyint.min(64);
    Ok(HardwareRequest { frames: u64::from(keyint) + 1, keyint, ..movie })
}

/// Validate a whole IVF movie or the output for `reordered_av1_trial`.
/// Return the av1C only after all samples, including EOF, agree. No
/// picture is exposed until the caller independently checks playback.
pub fn inspect_reordered_av1(request: HardwareRequest, stream: impl BufRead) -> io::Result<Vec<u8>> {
    reordered_av1_trial(request).map_err(io::Error::other)?;
    let grid = Av1Grid {
        width: request.width,
        height: request.height,
        fps_num: request.rate[0],
        fps_den: request.rate[1],
        frames: request.frames.try_into().map_err(io::Error::other)?,
        keyint: request.keyint,
    };
    let mut state: Option<ReorderedAv1> = None;
    read_reordered_ivf(grid, stream, |picture, bytes| {
        let sample = super::av1_sample(&bytes);
        let key = if let Some(validator) = &mut state {
            validator.push(sample).map_err(io::Error::other)?
        } else {
            state = Some(ReorderedAv1::start(&request, sample).map_err(io::Error::other)?);
            true
        };
        if key != (picture == Picture::Av1ShownKey) {
            return Err(io::Error::other("IVF and sample sync flags disagree"));
        }
        Ok(())
    })?;
    state.ok_or_else(|| io::Error::other("missing AV1 trial"))?.finish().map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_keeps_two_complete_groups_and_never_extends_a_short_movie() {
        let movie = HardwareRequest {
            codec: HardwareCodec::Av1,
            bit_depth: 8,
            width: 320,
            height: 192,
            rate: [30, 1],
            frames: 240,
            keyint: 60,
            bitrate_kbps: 500,
            quality: None,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let trial = reordered_av1_trial(movie).unwrap();
        assert!(trial.frames > u64::from(trial.keyint) && trial.frames <= movie.frames && trial.keyint >= 33);
        for n in [1, 10, 16, 32] {
            assert!(reordered_av1_trial(HardwareRequest { frames: n, ..movie }).is_err());
            assert!(reordered_av1_trial(HardwareRequest { keyint: n as u32, ..movie }).is_err());
        }
        let single = HardwareRequest { frames: 33, ..movie };
        assert_eq!(reordered_av1_trial(single).unwrap(), single);
    }
}
