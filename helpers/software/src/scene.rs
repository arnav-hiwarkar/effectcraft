//! A conservative starting strength for a single shot. SVT still fits
//! the AV1 scaling points and AR coefficients from its own frame residuals.

/// Constructed only from a validated, tightly packed 8-bit luma picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneNoise(u8);

impl SceneNoise {
    pub fn strength(self) -> u8 {
        self.0
    }

    /// Sample at most 192 disjoint 8x8 blocks, including quiet and rejected
    /// blocks in the denominator. A single noisy corner must not activate
    /// denoising across a clean composition.
    pub fn estimate(width: u32, height: u32, y: &[u8]) -> Option<Self> {
        if !(64..=4096).contains(&width) || !(64..=2160).contains(&height) || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return None;
        }
        let (w, h) = (width as usize, height as usize);
        if y.len() != w * h {
            return None;
        }
        let (cols, rows) = ((w / 8).min(16), (h / 8).min(12));
        let mut levels = Vec::with_capacity(rows * cols);
        let mut phases = Vec::with_capacity(rows * cols);
        for row in 0..rows {
            let top = (2 * row + 1) * h / (2 * rows) - 4;
            for col in 0..cols {
                let left = (2 * col + 1) * w / (2 * cols) - 4;
                if let Some((level, phase)) = block_level(&y[top * w + left..], w) {
                    levels.push(level);
                    phases.push(phase);
                }
            }
        }
        if levels.len() * 2 <= rows * cols {
            return None;
        }
        // Even isotropic energy can be a tiled graphic. A repeated
        // diagonal sign pattern across the sampled blocks is a veto.
        phases.sort_unstable();
        phases.dedup();
        if phases.len() * 4 < levels.len() * 3 {
            return None;
        }
        levels.sort_unstable();
        let median = levels[levels.len() / 2];
        let support = levels.iter().filter(|&&v| v.abs_diff(median) <= (median / 2).max(1)).count();
        (support * 2 > rows * cols).then_some(Self(median))
    }
}

// In each 2x2, the diagonal difference cancels a planar gradient.
// Independent samples with variance s² give each detail band variance
// 4s². Reject clipping, sharp edges, directional patterns, a coherent
// repeated phase and large differences between the four quadrant means.
fn block_level(block: &[u8], stride: usize) -> Option<(u8, u16)> {
    let mut energy = [0i32; 3];
    let mut sums = [0i32; 3];
    let mut quadrants = [0i32; 4];
    let mut phase = 0u16;
    let (mut lo, mut hi) = (255, 0);
    for r in (0..8).step_by(2) {
        for c in (0..8).step_by(2) {
            let at = r * stride + c;
            let [a, b, d, e] = [at, at + 1, at + stride, at + stride + 1].map(|i| i32::from(block[i]));
            lo = lo.min(a.min(b).min(d).min(e));
            hi = hi.max(a.max(b).max(d).max(e));
            quadrants[(r / 4) * 2 + c / 4] += a + b + d + e;
            let diagonal = a - b - d + e;
            phase = (phase << 1) | u16::from(diagonal > 0);
            for (k, value) in [a - b + d - e, a + b - d - e, diagonal].into_iter().enumerate() {
                energy[k] += value * value;
                sums[k] += value;
            }
        }
    }
    if lo <= 16 || hi >= 235 || hi - lo > 80 {
        return None;
    }
    let diagonal = energy[2];
    if energy.iter().zip(sums).any(|(&e, sum)| e * 4 < diagonal || e > 4 * diagonal || sum * sum > 6 * e) {
        return None;
    }
    let sigma = (f64::from(diagonal) / 64.0).sqrt().round() as u8;
    let spread = *quadrants.iter().max()? - *quadrants.iter().min()?;
    // Mapping luma sigma to the CLI scale is a heuristic. Decline a
    // sub-visible or extreme estimate rather than forcing a minimum dose.
    ((2..=16).contains(&sigma) && spread <= 24 * i32::from(sigma)).then_some((sigma, phase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_widespread_irregular_noise_sets_the_level() {
        let estimate = |y: &[u8]| SceneNoise::estimate(128, 96, y);
        let mut seed = 329u32;
        let mut noise = vec![0; 128 * 96];
        for value in &mut noise {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *value = (seed >> 28) as u8;
        }
        let quiet: Vec<_> = noise.iter().map(|&v| 88 + v).collect();
        let mut loud: Vec<_> = noise.iter().map(|&v| 80 + v * 2).collect();
        assert!(estimate(&loud).unwrap().strength() > estimate(&quiet).unwrap().strength());
        assert!(estimate(&quiet[1..]).is_none());
        let tiled: Vec<_> = (0..loud.len()).map(|i| loud[(i / 128 % 8) * 128 + i % 8]).collect();
        assert!(estimate(&tiled).is_none());
        loud[128 * 24..].fill(96);
        assert!(estimate(&loud).is_none());
        for (i, px) in loud.iter_mut().enumerate() {
            *px = if (i + i / 128) % 2 == 0 { 80 } else { 96 };
        }
        assert!(estimate(&loud).is_none());
        for (i, px) in loud.iter_mut().enumerate() {
            *px = 48 + (i % 128) as u8;
        }
        assert!(estimate(&loud).is_none());
        loud.fill(16);
        assert!(estimate(&loud).is_none());
    }
}
