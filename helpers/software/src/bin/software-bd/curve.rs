//! Average and peak log ratios on the intersection of two decoded quality ranges.
//! Each point covers the same film, so the duration factor in bitrate cancels.

#[derive(Clone)]
pub(super) struct Point {
    pub target: u32,
    pub bytes: u64,
    pub quality: Vec<f64>,
    pub micros: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct Delta {
    pub low: f64,
    pub high: f64,
    pub rate: Ratio,
    pub time: Option<Ratio>,
}

// Both ratios are candidate / baseline. The worst speed is therefore
// the reciprocal of the largest time ratio, even on nonmonotone timings.
#[derive(Clone, Copy)]
pub(super) struct Ratio {
    pub mean_log: f64,
    pub peak_log: f64,
    pub peak_quality: f64,
}

pub(super) fn compare(base: &[Point], candidate: &[Point], plane: usize) -> Result<Delta, &'static str> {
    // Both ladders are in increasing sweep target order. Do not sort
    // by quality, remove inconvenient points or extrapolate either tail.
    let qualities = |points: &[Point]| -> Result<Vec<f64>, &'static str> {
        let q: Vec<_> = points.iter().map(|p| p.quality.get(plane).copied()).collect::<Option<_>>().ok_or("missing quality metric")?;
        if q.len() < 4 || q.iter().any(|v| !v.is_finite() || (plane < 3 && *v <= 0.0)) {
            return Err("need four finite scores per curve and positive PSNR");
        }
        if points.windows(2).any(|w| w[0].target >= w[1].target || w[0].bytes >= w[1].bytes) || q.windows(2).any(|w| w[0] >= w[1]) {
            return Err("repeated or reversed target, actual bytes or quality");
        }
        Ok(q)
    };
    let a = qualities(base)?;
    let b = qualities(candidate)?;
    let low = a[0].max(b[0]);
    let high = a[a.len() - 1].min(b[b.len() - 1]);
    for q in [&a, &b] {
        if q.iter().filter(|&&v| (low..=high).contains(&v)).count() < 4 {
            return Err("need four points from each encoder inside the common quality interval");
        }
    }
    let ratio = |left: Vec<f64>, right: Vec<f64>| {
        let left = segments(&a, &left);
        let right = segments(&b, &right);
        let mean_log = (integral(&right, low, high) - integral(&left, low, high)) / (high - low);
        if !mean_log.is_finite() {
            return Err("non-finite integral");
        }
        let (peak_log, peak_quality) = peak_difference(&left, &right)?;
        Ok(Ratio { mean_log, peak_log, peak_quality })
    };
    let bytes = |points: &[Point]| points.iter().map(|p| (p.bytes as f64).ln()).collect();
    let time = |points: &[Point]| points.iter().map(|p| p.micros.map(|us| (us as f64).ln())).collect::<Option<Vec<_>>>();
    let rate = ratio(bytes(base), bytes(candidate))?;
    let time = match (time(base), time(candidate)) {
        (Some(left), Some(right)) => Some(ratio(left, right)?),
        _ => None,
    };
    Ok(Delta { low, high, rate, time })
}

// Shape-preserving cubic Hermite interpolation. Limit the one-sided
// endpoint estimate and flatten local extrema (wall time can turn around).
fn endpoint(h: f64, next: f64, d: f64, other: f64) -> f64 {
    let slope = ((2.0 * h + next) * d - h * other) / (h + next);
    if slope * d <= 0.0 {
        0.0
    } else if d * other < 0.0 && slope.abs() > 3.0 * d.abs() {
        3.0 * d
    } else {
        slope
    }
}

struct Segment {
    start: f64,
    end: f64,
    // Coefficients in ascending powers of (quality - start) / (end - start).
    coefficients: [f64; 4],
}

impl Segment {
    // Restrict to a subinterval and express it on [0, 1]. This gives both
    // ladders the same coordinate system even when their knots differ.
    fn restrict(&self, low: f64, high: f64) -> [f64; 4] {
        let [a, b, c, d] = self.coefficients;
        let t = (low - self.start) / (self.end - self.start);
        let h = (high - low) / (self.end - self.start);
        [a + t * (b + t * (c + t * d)), h * (b + t * (2.0 * c + 3.0 * t * d)), h * h * (c + 3.0 * t * d), h * h * h * d]
    }
}

fn segments(x: &[f64], y: &[f64]) -> Vec<Segment> {
    let h: Vec<_> = x.windows(2).map(|w| w[1] - w[0]).collect();
    let d: Vec<_> = y.windows(2).zip(&h).map(|(w, span)| (w[1] - w[0]) / span).collect();
    let last = h.len() - 1;
    let mut m = vec![0.0; x.len()];
    m[0] = endpoint(h[0], h[1], d[0], d[1]);
    m[last + 1] = endpoint(h[last], h[last - 1], d[last], d[last - 1]);
    for i in 1..=last {
        if d[i - 1] * d[i] > 0.0 {
            let left = 2.0 * h[i] + h[i - 1];
            let right = h[i] + 2.0 * h[i - 1];
            m[i] = (left + right) / (left / d[i - 1] + right / d[i]);
        }
    }

    (0..=last)
        .map(|i| {
            let change = y[i + 1] - y[i];
            let linear = h[i] * m[i];
            let quadratic = 3.0 * change - 2.0 * linear - h[i] * m[i + 1];
            let cubic = linear + h[i] * m[i + 1] - 2.0 * change;
            Segment { start: x[i], end: x[i + 1], coefficients: [y[i], linear, quadratic, cubic] }
        })
        .collect()
}

fn integral(curve: &[Segment], low: f64, high: f64) -> f64 {
    let mut sum = 0.0;
    for piece in curve {
        let l = low.max(piece.start);
        let r = high.min(piece.end);
        if l < r {
            let [a, b, c, d] = piece.restrict(l, r);
            sum += (r - l) * (a + b / 2.0 + c / 3.0 + d / 4.0);
        }
    }
    sum
}

// After compare validates both ladders, fit the decoded score directly against log payload.
// Swapping the arguments makes a positive peak a loss for the candidate.
pub(super) fn worst_quality_loss(base: &[Point], candidate: &[Point], plane: usize) -> Result<(f64, f64), &'static str> {
    let payload = |points: &[Point]| points.iter().map(|p| (p.bytes as f64).ln()).collect::<Vec<_>>();
    let a = payload(base);
    let b = payload(candidate);
    let low = a[0].max(b[0]);
    let high = a[a.len() - 1].min(b[b.len() - 1]);
    for x in [&a, &b] {
        if x.windows(2).any(|w| w[0] >= w[1]) || x.iter().filter(|&&v| (low..=high).contains(&v)).count() < 4 {
            return Err("need four distinct points per encoder in the payload overlap");
        }
    }
    let fit = |x: &[f64], points: &[Point]| segments(x, &points.iter().map(|p| p.quality[plane]).collect::<Vec<_>>());
    let (loss, log_bytes) = peak_difference(&fit(&b, candidate), &fit(&a, base))?;
    Ok((loss, log_bytes.exp()))
}

// Sweep the union of knots. The difference is cubic on each common
// interval, so checking knots alone (or a fixed grid) can miss its maximum.
fn peak_difference(mut base: &[Segment], mut candidate: &[Segment]) -> Result<(f64, f64), &'static str> {
    let mut peak = f64::NEG_INFINITY;
    let mut quality = 0.0;
    while let (Some(a), Some(b)) = (base.first(), candidate.first()) {
        let low = a.start.max(b.start);
        let high = a.end.min(b.end);
        if low < high {
            let left = a.restrict(low, high);
            let right = b.restrict(low, high);
            let [constant, linear, quadratic, cubic] = std::array::from_fn(|i| right[i] - left[i]);
            let mut check = |t: f64| {
                if (0.0..=1.0).contains(&t) {
                    let value = constant + t * (linear + t * (quadratic + t * cubic));
                    if value > peak {
                        peak = value;
                        quality = low + t * (high - low);
                    }
                }
            };
            check(0.0);
            check(1.0);
            // Solve 3d t² + 2c t + b = 0 without cancellation in the small root.
            let discriminant = quadratic * quadratic - 3.0 * cubic * linear;
            if !discriminant.is_finite() || !constant.is_finite() {
                return Err("non-finite fitted curve");
            }
            if discriminant > 0.0 {
                let q = -quadratic - discriminant.sqrt().copysign(quadratic);
                check(linear / q);
                if cubic != 0.0 {
                    check(q / (3.0 * cubic));
                }
            }
        }
        if a.end <= b.end {
            base = &base[1..];
        }
        if b.end <= a.end {
            candidate = &candidate[1..];
        }
    }
    if !peak.is_finite() {
        return Err("non-finite peak difference");
    }
    Ok((peak, quality))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ladder(indices: &[u32], bytes: u64, micros: u64) -> Vec<Point> {
        indices.iter().map(|&i| Point { target: 100 + i, bytes: bytes << i, quality: vec![30.0 + f64::from(i); 3], micros: Some(micros) }).collect()
    }

    #[test]
    fn irregular_ladders_compare_only_the_common_quality_range() {
        let a = ladder(&[0, 2, 3, 4, 6], 4, 300);
        let b = ladder(&[1, 2, 4, 5, 7], 3, 100);
        let result = compare(&a, &b, 0).unwrap();
        assert!(result.low > a[0].quality[0] && result.high < b[4].quality[0]);
        assert!((result.rate.mean_log.exp() - 0.75).abs() < 1e-10);
        assert!(((-result.time.unwrap().mean_log).exp() - 3.0).abs() < 1e-10);
    }

    #[test]
    fn equal_payload_loss_can_fall_between_passing_samples() {
        let base = ladder(&[0, 1, 2, 3, 4], 100, 300);
        let mut candidate = base.clone();
        // A steeper slope at the third knot pulls the preceding segment down.
        candidate[3].quality[0] += 0.1;
        let (loss, bytes) = worst_quality_loss(&base, &candidate, 0).unwrap();
        assert!(loss > 0.0);
        assert!(bytes > base[1].bytes as f64 && bytes < base[2].bytes as f64);
    }

    #[test]
    fn clipped_wall_time_integral_flattens_at_the_turning_points() {
        // First piece is 2x - x², the second falls symmetrically from 1 to 0.
        let area = integral(&segments(&[0.0, 1.0, 2.0, 3.0], &[0.0, 1.0, 0.0, 1.0]), 0.5, 2.0);
        assert!((area - (11.0 / 24.0 + 0.5)).abs() < 1e-10);
    }

    #[test]
    fn no_extrapolation_or_silent_chroma_repair() {
        let a = ladder(&[0, 1, 2, 3, 4], 1, 100);
        let mut b = ladder(&[2, 3, 4, 5], 1, 100);
        assert!(compare(&a, &b, 0).is_err());
        b = ladder(&[0, 1, 2, 3, 4], 1, 100);
        b[2].quality[2] = b[1].quality[2];
        assert!(compare(&a, &b, 0).is_ok());
        assert!(compare(&a, &b, 2).is_err());
    }

    #[test]
    fn signed_clipped_bd_rate_agrees_with_scipy() {
        // Original synthetic ladders. SciPy 1.11.4 PchipInterpolator(q, log(bytes))
        // integrated from -8 to 62, then 100 * expm1((candidate - base) / 70).
        let points = |q: &[i32], r: &[u64]| -> Vec<Point> {
            q.iter()
                .zip(r)
                .enumerate()
                .map(|(i, (&score, &bytes))| Point { target: 100 + i as u32, bytes, quality: vec![30.0, 31.0, 32.0, 85.0, f64::from(score)], micros: None })
                .collect()
        };
        let a = points(&[-12, 8, 21, 33, 49, 62], &[90, 170, 330, 540, 790, 1110]);
        let b = points(&[-8, 7, 25, 31, 43, 56, 71], &[74, 155, 290, 410, 580, 855, 1390]);
        let result = compare(&a, &b, 4).unwrap();
        assert!((100.0 * result.rate.mean_log.exp_m1() + 15.187718995202552).abs() < 1e-10);
        // Independently maximize the same two SciPy splines over the intersection.
        assert!((100.0 * result.rate.peak_log.exp_m1() + 5.096793384387272).abs() < 1e-9);
        assert!((result.rate.peak_quality - 7.56069079).abs() < 1e-6);
    }
}
