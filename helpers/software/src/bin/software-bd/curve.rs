//! Average log ratios on the intersection of two decoded quality ranges.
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
    pub log_rate: f64,
    pub log_speed: Option<f64>,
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
    let mean = |q: &[f64], logs: Vec<f64>| integral(q, &logs, low, high) / (high - low);
    let bytes = |points: &[Point]| points.iter().map(|p| (p.bytes as f64).ln()).collect();
    let time = |points: &[Point]| points.iter().map(|p| p.micros.map(|us| (us as f64).ln())).collect::<Option<Vec<_>>>();
    let log_rate = mean(&b, bytes(candidate)) - mean(&a, bytes(base));
    let log_speed = match (time(base), time(candidate)) {
        (Some(left), Some(right)) => Some(mean(&a, left) - mean(&b, right)),
        _ => None,
    };
    if !log_rate.is_finite() || log_speed.is_some_and(|s| !s.is_finite()) {
        return Err("non-finite integral");
    }
    Ok(Delta { low, high, log_rate, log_speed })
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

fn integral(x: &[f64], y: &[f64], low: f64, high: f64) -> f64 {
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

    let mut sum = 0.0;
    for i in 0..=last {
        let a = low.max(x[i]);
        let b = high.min(x[i + 1]);
        if a >= b {
            continue;
        }
        // Integrate the cubic in normalized segment coordinates exactly.
        let change = y[i + 1] - y[i];
        let linear = h[i] * m[i];
        let quadratic = 3.0 * change - 2.0 * linear - h[i] * m[i + 1];
        let cubic = linear + h[i] * m[i + 1] - 2.0 * change;
        let area = |at: f64| {
            let t = (at - x[i]) / h[i];
            h[i] * t * (y[i] + t * (linear / 2.0 + t * (quadratic / 3.0 + t * cubic / 4.0)))
        };
        sum += area(b) - area(a);
    }
    sum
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
        assert!((result.log_rate.exp() - 0.75).abs() < 1e-10);
        assert!((result.log_speed.unwrap().exp() - 3.0).abs() < 1e-10);
    }

    #[test]
    fn clipped_wall_time_integral_flattens_at_the_turning_points() {
        // First piece is 2x - x², the second falls symmetrically from 1 to 0.
        let area = integral(&[0.0, 1.0, 2.0, 3.0], &[0.0, 1.0, 0.0, 1.0], 0.5, 2.0);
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
        assert!((100.0 * result.log_rate.exp_m1() + 15.187718995202552).abs() < 1e-10);
    }
}
