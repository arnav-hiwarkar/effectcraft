//! Bjøntegaard rate comparison for a pair of measured sweeps.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Positive rate, in the same units for both curves.
    pub rate: f64,
    pub psnr: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveError {
    TooFewPoints,
    NonFinite,
    NonPositiveRate,
    DuplicatePsnr,
    NoOverlap,
}

/// Candidate rate change relative to the reference, in percent. Negative means fewer bits.
/// Sort by PSNR and integrate piecewise-linear log10(rate) exactly on the shared interval.
/// No extrapolation, cubic overshoot or requirement for matching sample positions.
pub fn bd_rate(reference: &[Point], candidate: &[Point]) -> Result<f64, CurveError> {
    let a = curve(reference)?;
    let b = curve(candidate)?;
    let lo = a[0].psnr.max(b[0].psnr);
    let hi = a[a.len() - 1].psnr.min(b[b.len() - 1].psnr);
    if hi <= lo {
        return Err(CurveError::NoOverlap);
    }
    if !(hi - lo).is_finite() {
        return Err(CurveError::NonFinite);
    }
    let delta = mean_log_rate(&b, lo, hi) - mean_log_rate(&a, lo, hi);
    let percent = 100.0 * (delta * std::f64::consts::LN_10).exp_m1();
    if percent.is_finite() { Ok(percent) } else { Err(CurveError::NonFinite) }
}

fn curve(points: &[Point]) -> Result<Vec<Point>, CurveError> {
    if points.len() < 4 {
        return Err(CurveError::TooFewPoints);
    }
    let mut sorted = points.to_vec();
    for p in &mut sorted {
        if !p.psnr.is_finite() || !p.rate.is_finite() {
            return Err(CurveError::NonFinite);
        }
        if p.rate <= 0.0 {
            return Err(CurveError::NonPositiveRate);
        }
        p.rate = p.rate.log10();
    }
    sorted.sort_unstable_by(|a, b| a.psnr.total_cmp(&b.psnr));
    for pair in sorted.windows(2) {
        let width = pair[1].psnr - pair[0].psnr;
        if width == 0.0 {
            return Err(CurveError::DuplicatePsnr);
        }
        if !width.is_finite() {
            return Err(CurveError::NonFinite);
        }
    }
    Ok(sorted)
}

fn mean_log_rate(curve: &[Point], lo: f64, hi: f64) -> f64 {
    let mut mean = 0.0;
    for pair in curve.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let left = lo.max(a.psnr);
        let right = hi.min(b.psnr);
        if left < right {
            let at = |x| a.rate + (b.rate - a.rate) * ((x - a.psnr) / (b.psnr - a.psnr));
            mean += (at(left) + at(right)) * 0.5 * ((right - left) / (hi - lo));
        }
    }
    mean
}

#[cfg(test)]
mod tests {
    use super::*;

    // Analytical curve doubling in rate per dB, sampled out of order.
    fn sweep() -> [Point; 4] {
        [0.0, 3.0, 1.0, 5.0].map(|psnr| Point { psnr, rate: 2.0_f64.powf(psnr) })
    }

    #[test]
    fn identity_and_uniform_rate_scaling() {
        let a = sweep();
        let half = a.map(|p| Point { rate: p.rate / 2.0, ..p });
        assert!(bd_rate(&a, &a).unwrap().abs() < 1e-10);
        assert!((bd_rate(&a, &half).unwrap() + 50.0).abs() < 1e-10);
        assert!((bd_rate(&half, &a).unwrap() - 100.0).abs() < 1e-10);
    }

    #[test]
    fn psnr_gain_uses_only_overlap_with_interpolated_endpoints() {
        let a = sweep();
        let shifted = a.map(|p| Point { psnr: p.psnr + 0.5, ..p });
        let expected = 100.0 * (2.0_f64.sqrt().recip() - 1.0);
        assert!((bd_rate(&a, &shifted).unwrap() - expected).abs() < 1e-10);

        // The tails outside [1, 5] have different slopes but cannot affect the shared curve.
        let mut b = [a[2], a[1], a[3], Point { psnr: 7.0, rate: 1024.0 }];
        b.swap(0, 3);
        let mut reference = a;
        reference[0].rate = 0.001;
        assert!(bd_rate(&reference, &b).unwrap().abs() < 1e-10);
    }

    #[test]
    fn refuses_ambiguous_or_unusable_sweeps() {
        let a = sweep();
        assert_eq!(bd_rate(&a[..3], &a), Err(CurveError::TooFewPoints));
        for shift in [5.0, 6.0] {
            assert_eq!(bd_rate(&a, &a.map(|p| Point { psnr: p.psnr + shift, ..p })), Err(CurveError::NoOverlap));
        }
        let mut b = a;
        b[0] = b[1];
        assert_eq!(bd_rate(&a, &b), Err(CurveError::DuplicatePsnr));
        b[0].psnr = f64::NAN;
        assert_eq!(bd_rate(&a, &b), Err(CurveError::NonFinite));
        b[0] = Point { psnr: 0.0, rate: f64::INFINITY };
        assert_eq!(bd_rate(&a, &b), Err(CurveError::NonFinite));
        b[0].rate = 0.0;
        assert_eq!(bd_rate(&a, &b), Err(CurveError::NonPositiveRate));
    }
}
