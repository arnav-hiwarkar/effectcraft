//! The packed FFmpeg recipes borrow one tight surface from Export and return
//! immediately after copying it into a writer credit. Planar fallbacks must
//! preserve the same interleaving and, for P010, all ten bits.
use super::{ExportError, I420, Job, Limits, holds};

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Surface(&'a [u8]),
    Eight([&'a [u8]; 3]),
    Ten([&'a [u16]; 3]),
}

impl Input<'_> {
    fn valid(self, pixels: usize, depth: u8) -> bool {
        let lengths = [pixels, pixels / 4, pixels / 4];
        match self {
            Self::Surface(bytes) => match depth {
                8 => bytes.len() == pixels * 3 / 2,
                10 => bytes.len() == pixels * 3 && bytes.as_chunks::<2>().0.iter().all(|word| word[0] & 63 == 0),
                _ => false,
            },
            Self::Eight(planes) => depth == 8 && planes.map(<[u8]>::len) == lengths,
            Self::Ten(planes) => depth == 10 && planes.map(<[u16]>::len) == lengths && planes.into_iter().flatten().all(|&v| v < 1024),
        }
    }

    fn copy(self, frame: &mut I420) {
        frame.y.clear();
        frame.u.clear();
        frame.v.clear();
        match self {
            Self::Surface(bytes) => {
                let (y, uv) = bytes.split_at(bytes.len() / 3 * 2);
                frame.y.extend_from_slice(y);
                frame.u.extend_from_slice(uv);
            }
            Self::Eight([y, u, v]) => {
                frame.y.extend_from_slice(y);
                frame.u.extend(u.iter().zip(v).flat_map(|(&u, &v)| [u, v]));
            }
            Self::Ten([y, u, v]) => {
                let code = |x: u16| (x << 6).to_le_bytes();
                frame.y.extend(y.iter().copied().flat_map(code));
                frame.u.extend(u.iter().zip(v).flat_map(|(&u, &v)| [u, v]).flat_map(code));
            }
        }
    }
}

impl Job<'_> {
    pub(super) fn submit_packed(&mut self, input: Input<'_>) -> Result<(), ExportError> {
        self.usable()?;
        let limits = Limits { stop: self.stop, by: None };
        limits.check()?;
        let depth = self.samples.provider.surface_depth();
        let holds::Session::Pipe { stream, .. } = self.stream.active()? else {
            return Err(ExportError::Encode("unexpected packed input for held pictures".into()));
        };
        if !depth.is_some_and(|depth| input.valid(stream.pixels, depth)) {
            return Err(ExportError::Encode("incorrect FFmpeg input depth, sample alignment or plane size".into()));
        }
        Ok(stream.submit(limits, |frame| input.copy(frame))?)
    }
}

pub(super) fn trial(frame: &mut I420, width: usize, pixels: usize, depth: u8, index: u32) {
    let step = if depth == 10 { 2 } else { 1 };
    // An 8-bit code scaled by four and left aligned has a zero low byte.
    frame.y.resize(step * pixels, 0);
    frame.u.resize(step * pixels / 2, 0);
    frame.v.clear();
    let edge = (index as usize * 4) % 48;
    for row in frame.y.chunks_exact_mut(step * width) {
        for (x, sample) in row.chunks_exact_mut(step).enumerate() {
            sample[step - 1] = if (edge..edge + 8).contains(&x) { 200 } else { 96 };
        }
    }
    for uv in frame.u.chunks_exact_mut(step) {
        uv[step - 1] = 128;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::software::Software;

    #[test]
    fn planar_fallback_matches_the_surface_and_rejects_truncation_or_lost_precision() {
        let mut slot = I420::default();
        let eight = Input::Eight([&[16, 30, 40, 50, 60, 70, 80, 235], &[90, 91], &[111, 112]]);
        assert!(eight.valid(8, 8));
        assert!(!eight.valid(8, 10));
        eight.copy(&mut slot);
        assert_eq!(slot.u, [90, 111, 91, 112]);
        let ten = Input::Ten([&[65, 66, 67, 68, 69, 70, 71, 940], &[513, 515], &[641, 643]]);
        assert!(ten.valid(8, 10));
        assert!(!ten.valid(8, 8));
        ten.copy(&mut slot);
        let packed: Vec<_> = [65u16, 66, 67, 68, 69, 70, 71, 940, 513, 641, 515, 643].into_iter().flat_map(|v| (v * 64).to_le_bytes()).collect();
        assert_eq!([slot.y.as_slice(), &slot.u, &slot.v].concat(), packed);
        let mut direct = I420::default();
        let surface = Input::Surface(&packed);
        assert!(surface.valid(8, 10));
        surface.copy(&mut direct);
        assert_eq!((direct.y, direct.u, direct.v), (slot.y, slot.u, slot.v));
        assert!(!Input::Surface(&packed[1..]).valid(8, 10));
        assert!(!Input::Surface(&[1; 24]).valid(8, 10));
        assert!(!Input::Ten([&[64; 8], &[512; 2], &[512, 1024]]).valid(8, 10));
    }

    #[test]
    fn pinned_recipes_never_convert_the_wrong_request_to_fit() {
        use effectcraft_export::{HardwareCodec, HardwareRequest};
        for (recipe, depth) in [("ffmpeg-x265", 8), ("ffmpeg-x265-10", 10)] {
            assert!(Software::parse(recipe, "installed").unwrap().is_err());
            let api = format!("{recipe}@sha256:{}", "ba".repeat(32));
            let encoder = Software::parse(&api, "installed").unwrap().unwrap();
            let request = HardwareRequest {
                codec: HardwareCodec::Hevc,
                bit_depth: depth,
                quality: None,
                frames: 12,
                width: 320,
                height: 180,
                rate: [30000, 1001],
                bitrate_kbps: 2000,
                keyint: 8,
                primaries: 1,
                transfer: 1,
                matrix: 1,
            };
            let whole = encoder.request(&request).unwrap();
            assert_eq!(super::super::trial_request(whole).provider.surface_depth(), Some(depth));
            for bad in [
                HardwareRequest { bit_depth: 18 - depth, ..request },
                HardwareRequest { codec: HardwareCodec::Av1, ..request },
                HardwareRequest { width: 319, ..request },
                HardwareRequest { quality: Some(80), ..request },
                HardwareRequest { transfer: 16, ..request },
            ] {
                assert!(encoder.request(&bad).is_err());
            }
        }
    }
}
