//! Exact adjacent I420 pairs can share a spatial score. Temporal metrics
//! must still receive every picture at its original position.
use std::io::{self, Read};

use super::invalid;

#[derive(Default)]
pub(super) struct Holds {
    // Inclusive bounds of the skipped pictures, zero-based. The first
    // picture of each run is always retained, even for a one-frame clip.
    spans: Vec<(u32, u32)>,
}

impl Holds {
    fn repeated(&mut self, frame: u32) {
        if let Some((_, end)) = self.spans.last_mut()
            && *end + 1 == frame
        {
            *end = frame;
        } else if self.spans.len() < 32 {
            // Bound filter length and expression depth. Further runs use
            // ordinary per-frame PNGs, including their original weights.
            self.spans.push((frame, frame));
        }
    }

    pub(super) fn filter(&self) -> String {
        if self.spans.is_empty() {
            return String::new();
        }
        let skipped = self.spans.iter().map(|(a, b)| format!("between(n,{a},{b})")).collect::<Vec<_>>().join("+");
        format!("select='not({skipped})',")
    }

    pub(super) fn pairs(&self, frames: u32) -> u32 {
        frames - self.spans.iter().map(|&(a, b)| b - a + 1).sum::<u32>()
    }

    pub(super) fn mean(&self, frames: u32, mut score: impl FnMut(u32) -> io::Result<f64>) -> io::Result<f64> {
        let mut spans = self.spans.as_slice();
        let mut sum = 0.0;
        let mut frame = 0;
        for png in 1..=self.pairs(frames) {
            let value = score(png)?;
            sum += value;
            frame += 1;
            if let Some((&(start, end), rest)) = spans.split_first()
                && frame == start
            {
                // Preserve the original order and rounding, even for signed scores.
                for _ in start..=end {
                    sum += value;
                }
                frame = end + 1;
                spans = rest;
            }
        }
        if frame != frames || !spans.is_empty() {
            return Err(invalid("incomplete spatial score coverage"));
        }
        Ok(sum / f64::from(frames))
    }
}

// Read directly into alternating slots, never clone a picture. A pair of
// UHD I420 comparisons needs just under 48 MiB. Allocation refusal or
// larger geometry falls back to the streaming scan. Drop before FFmpeg.
fn history(sizes: [u64; 3], frames: u32) -> Option<Vec<u8>> {
    let bytes = sizes.into_iter().try_fold(0_u64, u64::checked_add)?.checked_mul(4)?;
    if frames < 2 || bytes > 48 << 20 {
        return None;
    }
    let mut storage = Vec::new();
    storage.try_reserve_exact(bytes as usize).ok()?;
    storage.resize(bytes as usize, 0);
    Some(storage)
}

fn error(a: &[u8], b: &[u8]) -> u64 {
    a.iter().zip(b).map(|(&x, &y)| u64::from(x.abs_diff(y)).pow(2)).sum()
}

pub(super) fn psnr(mut reference: impl Read, mut decoded: impl Read, sizes: [u64; 3], frames: u32) -> io::Result<([f64; 3], Holds)> {
    let mut holds = Holds::default();
    let mut sse = [0_u128; 3];
    if let Some(mut storage) = history(sizes, frames) {
        let half = storage.len() / 2;
        let (mut previous, mut current) = storage.split_at_mut(half);
        let mut errors = [0_u64; 3];
        for i in 0..frames {
            let (a, b) = current.split_at_mut(half / 2);
            reference.read_exact(a)?;
            decoded.read_exact(b)?;
            if i > 0 && current == previous {
                holds.repeated(i);
            } else {
                let (a, b) = current.split_at(half / 2);
                let mut at = 0;
                for (plane, len) in sizes.into_iter().enumerate() {
                    let end = at + len as usize;
                    errors[plane] = error(&a[at..end], &b[at..end]);
                    at = end;
                }
            }
            for (sum, value) in sse.iter_mut().zip(errors) {
                *sum += u128::from(value);
            }
            std::mem::swap(&mut previous, &mut current);
        }
    } else {
        let (mut a, mut b) = ([0u8; 16384], [0u8; 16384]);
        for _ in 0..frames {
            for (plane, mut left) in sizes.into_iter().enumerate() {
                while left > 0 {
                    let n = left.min(a.len() as u64) as usize;
                    reference.read_exact(&mut a[..n])?;
                    decoded.read_exact(&mut b[..n])?;
                    sse[plane] += u128::from(error(&a[..n], &b[..n]));
                    left -= n as u64;
                }
            }
        }
    }
    if sse.contains(&0) {
        return Err(invalid("lossless plane has infinite PSNR"));
    }
    let scores = std::array::from_fn(|i| 10.0 * (255.0_f64.powi(2) * sizes[i] as f64 * f64::from(frames) / sse[i] as f64).log10());
    Ok((scores, holds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_members_of_the_pair_and_every_plane_must_repeat() {
        // Original 2x2 I420. Opposite U errors give equal SSE, but different
        // pictures. Then only reference V changes. Neither is a hold.
        let a = [80_u8; 6];
        let mut b = a;
        b[5] += 1;
        let x = [81, 81, 81, 81, 81, 82];
        let mut y = x;
        y[4] = 79;
        let reference = [a, a, a, b, b, b].concat();
        let decoded = [x, x, y, y, y, y].concat();
        let (planes, holds) = psnr(&reference[..], &decoded[..], [4, 1, 1], 6).unwrap();
        let mut visited = Vec::new();
        let mean = holds
            .mean(6, |i| {
                visited.push(i);
                Ok([98.0, -6.0, 35.5][i as usize - 1])
            })
            .unwrap();
        assert_eq!(visited, [1, 2, 3]);
        assert_eq!(mean, (98.0 + 98.0 - 6.0 + 35.5 * 3.0) / 6.0);
        let expected_v = 10.0 * (255.0_f64.powi(2) * 6.0 / (3.0 * 4.0 + 3.0)).log10();
        assert!((planes[2] - expected_v).abs() < 1e-10);
        assert!(psnr(&reference[..], &decoded[..decoded.len() - 1], [4, 1, 1], 6).is_err());
    }

    #[test]
    fn long_holds_keep_temporal_weight_and_a_new_score_after_the_seam() {
        let reference = [80_u8; 6 * 121];
        let mut decoded = [84_u8; 6 * 121];
        decoded[6 * 60] = 85;
        let (_, holds) = psnr(&reference[..], &decoded[..], [4, 1, 1], 121).unwrap();
        assert_eq!(holds.pairs(121), 3);
        let dense: f64 = (0..121).map(|i| if i == 60 { -13.7 } else { 98.1 }).sum();
        let pooled = holds.mean(121, |i| Ok(if i == 2 { -13.7 } else { 98.1 })).unwrap();
        assert_eq!(pooled, dense / 121.0);
        assert!(holds.mean(121, |i| if i == 2 { Err(invalid("failed seam")) } else { Ok(98.1) }).is_err());
    }

    #[test]
    fn exhausted_filter_budget_scores_remaining_frames_individually() {
        let mut holds = Holds::default();
        for i in (1..200).step_by(2) {
            holds.repeated(i);
        }
        let mut calls = 0;
        let mean = holds
            .mean(200, |_| {
                calls += 1;
                Ok(81.0)
            })
            .unwrap();
        assert!(calls > 100 && calls < 200);
        assert_eq!(mean, 81.0);
    }
}
