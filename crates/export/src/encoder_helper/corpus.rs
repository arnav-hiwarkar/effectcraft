//! P3 gate for measured whole exports. Each class gets equal weight.
//!
//! A full pass requires all ten encodes, ≥3× geometric mean speedup, and a
//! 1× speed floor and BD-rate ≤0% **on every scene**. A faster scene cannot
//! offset a slowdown or a rate regression. Matched size and memory are diagnostic.
//! Explicit alpha refusal leaves nine encodes subject to the same thresholds
//! and can earn only [`Verdict::PassWithAlphaFallback`].

use super::bdrate::{CurveError, Point, bd_rate};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneClass {
    Demo,
    Title,
    Cards,
    Moving,
    Footage,
    Heavy,
    FourK,
    Alpha,
    TenBit,
    OddSize,
}

impl SceneClass {
    pub const ALL: [Self; 10] =
        [Self::Demo, Self::Title, Self::Cards, Self::Moving, Self::Footage, Self::Heavy, Self::FourK, Self::Alpha, Self::TenBit, Self::OddSize];

    /// Stable labels for corpus results.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Demo => "demo",
            Self::Title => "title",
            Self::Cards => "cards",
            Self::Moving => "moving",
            Self::Footage => "footage",
            Self::Heavy => "heavy",
            Self::FourK => "4K",
            Self::Alpha => "alpha",
            Self::TenBit => "10-bit",
            Self::OddSize => "odd",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MatchedBytes {
    pub baseline: u64,
    pub candidate: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Measurements<'a> {
    /// Baseline wall time divided by candidate wall time for the entire export.
    pub speedup: f64,
    pub baseline: &'a [Point],
    pub candidate: &'a [Point],
    /// Output sizes at matched quality, when measured independently of the sweeps.
    pub matched_bytes: Option<MatchedBytes>,
    /// Candidate peak memory divided by baseline peak memory.
    pub peak_memory_ratio: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub enum Outcome<'a> {
    Encoded(Measurements<'a>),
    /// Alpha only. No candidate measurements can be attributed to the fallback.
    RefusedFallback,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneReport {
    pub class: SceneClass,
    pub speedup: f64,
    pub bd_rate_pct: f64,
    /// Candidate size change relative to baseline. Negative means smaller.
    pub size_delta_pct: Option<f64>,
    pub peak_memory_ratio: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Missing(SceneClass),
    Duplicate(SceneClass),
    UnexpectedFallback(SceneClass),
    InvalidSpeedup(SceneClass),
    InvalidBytes(SceneClass),
    InvalidPeakMemory(SceneClass),
    InvalidCurve(SceneClass, CurveError),
    SlowerThanBaseline(SceneClass),
    RateRegression(SceneClass),
    BelowGeomeanTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    PassWithAlphaFallback,
    Fail,
}

/// Aggregates cover valid, unambiguous encodes only, even for a failed gate.
/// They are absent if there are no such encodes. Ties follow [`SceneClass::ALL`].
#[derive(Debug)]
pub struct Report {
    pub encoded: Vec<SceneReport>,
    pub alpha_fallback: bool,
    pub geomean_speedup: Option<f64>,
    pub worst_speedup: Option<SceneReport>,
    pub worst_bd_rate: Option<SceneReport>,
    pub reasons: Vec<Failure>,
}

impl Report {
    pub fn verdict(&self) -> Verdict {
        if !self.reasons.is_empty() {
            Verdict::Fail
        } else if self.alpha_fallback {
            Verdict::PassWithAlphaFallback
        } else {
            Verdict::Pass
        }
    }
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn measure(class: SceneClass, input: Measurements<'_>) -> Result<SceneReport, Failure> {
    if !positive(input.speedup) {
        return Err(Failure::InvalidSpeedup(class));
    }
    if input.peak_memory_ratio.is_some_and(|ratio| !positive(ratio)) {
        return Err(Failure::InvalidPeakMemory(class));
    }
    let size_delta_pct = match input.matched_bytes {
        Some(MatchedBytes { baseline: 0, .. } | MatchedBytes { candidate: 0, .. }) => return Err(Failure::InvalidBytes(class)),
        Some(MatchedBytes { baseline, candidate }) => Some(100.0 * (candidate as f64 / baseline as f64 - 1.0)),
        None => None,
    };
    let bd_rate_pct = bd_rate(input.baseline, input.candidate).map_err(|error| Failure::InvalidCurve(class, error))?;
    Ok(SceneReport { class, speedup: input.speedup, bd_rate_pct, size_delta_pct, peak_memory_ratio: input.peak_memory_ratio })
}

// Only an explicit alpha fallback may omit a measurement without failing.
fn scene_result(class: SceneClass, inputs: &[(SceneClass, Outcome<'_>)]) -> Result<Option<SceneReport>, Failure> {
    let mut entries = inputs.iter().filter(|(key, _)| *key == class);
    let &(_, outcome) = entries.next().ok_or(Failure::Missing(class))?;
    if entries.next().is_some() {
        return Err(Failure::Duplicate(class));
    }
    match outcome {
        Outcome::RefusedFallback if class == SceneClass::Alpha => Ok(None),
        Outcome::RefusedFallback => Err(Failure::UnexpectedFallback(class)),
        Outcome::Encoded(input) => measure(class, input).map(Some),
    }
}

/// Evaluate exactly one outcome per class. Reject all copies of a duplicate
/// so input order cannot select the more favorable measurement.
pub fn evaluate(inputs: &[(SceneClass, Outcome<'_>)]) -> Report {
    let mut encoded = Vec::new();
    let mut reasons = Vec::new();
    let mut alpha_fallback = false;
    for class in SceneClass::ALL {
        match scene_result(class, inputs) {
            Err(error) => reasons.push(error),
            Ok(None) => alpha_fallback = true,
            Ok(Some(scene)) => {
                if scene.speedup < 1.0 {
                    reasons.push(Failure::SlowerThanBaseline(class));
                }
                if scene.bd_rate_pct > 0.0 {
                    reasons.push(Failure::RateRegression(class));
                }
                encoded.push(scene);
            }
        }
    }

    let worst_speedup = encoded.iter().copied().min_by(|a, b| a.speedup.total_cmp(&b.speedup));
    let worst_bd_rate = encoded.iter().copied().min_by(|a, b| b.bd_rate_pct.total_cmp(&a.bd_rate_pct));
    let geomean_speedup = worst_speedup.map(|slowest| {
        let log_sum: f64 = encoded.iter().map(|s| s.speedup.ln()).sum();
        let fastest = encoded.iter().fold(slowest.speedup, |max, s| max.max(s.speedup));
        // Keep rounding at the threshold and the extremes within the observed range.
        (log_sum / encoded.len() as f64).exp().clamp(slowest.speedup, fastest)
    });
    if geomean_speedup.is_some_and(|speedup| speedup < 3.0) {
        reasons.push(Failure::BelowGeomeanTarget);
    }
    Report { encoded, alpha_fallback, geomean_speedup, worst_speedup, worst_bd_rate, reasons }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SceneClass::{Alpha, Cards, Demo, Footage, FourK, Heavy, OddSize, TenBit, Title};

    fn sweep(scale: f64) -> [Point; 4] {
        [1.0, 2.0, 4.0, 8.0].map(|rate| Point { rate: rate * scale, psnr: 30.0 + rate })
    }

    fn sample(points: &[Point], speedup: f64) -> Measurements<'_> {
        Measurements { speedup, baseline: points, candidate: points, matched_bytes: None, peak_memory_ratio: None }
    }

    fn corpus(input: Measurements<'_>) -> [(SceneClass, Outcome<'_>); 10] {
        SceneClass::ALL.map(|class| (class, Outcome::Encoded(input)))
    }

    fn replace<'a>(inputs: &mut [(SceneClass, Outcome<'a>)], class: SceneClass, outcome: Outcome<'a>) {
        inputs.iter_mut().find(|(key, _)| *key == class).unwrap().1 = outcome;
    }

    #[test]
    fn inclusive_targets_and_optional_diagnostics() {
        let baseline = sweep(1.0);
        let candidate = sweep(0.5);
        let input = sample(&baseline, 3.0);
        let mut inputs = corpus(input);
        let smaller =
            Measurements { candidate: &candidate, matched_bytes: Some(MatchedBytes { baseline: 800, candidate: 600 }), peak_memory_ratio: Some(1.25), ..input };
        replace(&mut inputs, TenBit, Outcome::Encoded(smaller));
        let report = evaluate(&inputs);
        assert_eq!(report.verdict(), Verdict::Pass);
        assert_eq!(report.encoded.len(), 10);
        let scene = report.encoded.iter().find(|s| s.class == TenBit).unwrap();
        assert!((scene.bd_rate_pct + 50.0).abs() < 1e-10);
        assert!((scene.size_delta_pct.unwrap() + 25.0).abs() < 1e-10);
        assert_eq!(scene.peak_memory_ratio, smaller.peak_memory_ratio);
    }

    #[test]
    fn missing_alpha_and_duplicate_encodes_each_fail() {
        let baseline = sweep(1.0);
        let mut inputs = corpus(sample(&baseline, 4.0)).to_vec();
        inputs.retain(|(class, _)| *class != Alpha);
        let missing = evaluate(&inputs);
        assert_eq!(missing.verdict(), Verdict::Fail);
        assert_eq!(missing.reasons, [Failure::Missing(Alpha)]);
        inputs.push((Alpha, Outcome::RefusedFallback));
        inputs.push((Demo, Outcome::Encoded(sample(&baseline, 10.0))));
        let report = evaluate(&inputs);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert_eq!(report.reasons, [Failure::Duplicate(Demo)]);
        assert!(!report.encoded.iter().any(|s| s.class == Demo));
    }

    #[test]
    fn one_rate_regression_vetoes_a_fast_corpus() {
        let baseline = sweep(1.0);
        let larger = sweep(1.01);
        let input = sample(&baseline, 4.0);
        let mut inputs = corpus(input);
        replace(&mut inputs, Footage, Outcome::Encoded(Measurements { candidate: &larger, ..input }));
        let report = evaluate(&inputs);
        assert!(report.geomean_speedup.unwrap() >= 3.0);
        assert_eq!(report.worst_bd_rate.unwrap().class, Footage);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert_eq!(report.reasons, [Failure::RateRegression(Footage)]);
    }

    #[test]
    fn one_slow_scene_vetoes_a_fast_corpus() {
        let baseline = sweep(1.0);
        let mut inputs = corpus(sample(&baseline, 4.0));
        replace(&mut inputs, Heavy, Outcome::Encoded(sample(&baseline, 0.5)));
        let report = evaluate(&inputs);
        assert!(report.geomean_speedup.unwrap() >= 3.0);
        assert_eq!(report.worst_speedup.unwrap().class, Heavy);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert_eq!(report.reasons, [Failure::SlowerThanBaseline(Heavy)]);
    }

    #[test]
    fn equal_counts_at_one_and_four_average_two_geometrically() {
        let baseline = sweep(1.0);
        let mut inputs = corpus(sample(&baseline, 4.0));
        for (_, outcome) in &mut inputs[..5] {
            *outcome = Outcome::Encoded(sample(&baseline, 1.0));
        }
        let report = evaluate(&inputs);
        assert!((report.geomean_speedup.unwrap() - 2.0).abs() < 1e-12);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert_eq!(report.reasons, [Failure::BelowGeomeanTarget]);
    }

    #[test]
    fn geomean_handles_an_overflowing_product_and_no_measurements() {
        let baseline = sweep(1.0);
        let mut inputs = corpus(sample(&baseline, 1e100));
        for (_, outcome) in &mut inputs[5..] {
            *outcome = Outcome::Encoded(sample(&baseline, 1e-100));
        }
        assert!((evaluate(&inputs).geomean_speedup.unwrap() - 1.0).abs() < 1e-12);

        let empty = evaluate(&[]);
        assert_eq!(empty.verdict(), Verdict::Fail);
        assert!(empty.geomean_speedup.is_none());
        assert!(empty.worst_speedup.is_none());
        assert!(empty.worst_bd_rate.is_none());
    }

    #[test]
    fn only_alpha_can_fall_back_and_it_contributes_no_measurements() {
        let baseline = sweep(1.0);
        let mut inputs = corpus(sample(&baseline, 3.0));
        replace(&mut inputs, Alpha, Outcome::RefusedFallback);
        let report = evaluate(&inputs);
        assert_eq!(report.verdict(), Verdict::PassWithAlphaFallback);
        assert!(report.alpha_fallback);
        assert_eq!(report.encoded.len(), 9);
        assert!(!report.encoded.iter().any(|s| s.class == Alpha));
        assert!((report.geomean_speedup.unwrap() - 3.0).abs() < 1e-12);

        replace(&mut inputs, OddSize, Outcome::RefusedFallback);
        let report = evaluate(&inputs);
        assert!(report.alpha_fallback);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert_eq!(report.reasons, [Failure::UnexpectedFallback(OddSize)]);
    }

    #[test]
    fn invalid_inputs_cannot_disappear_into_the_average() {
        let baseline = sweep(1.0);
        let input = sample(&baseline, 4.0);
        let mut inputs = corpus(input);
        replace(&mut inputs, Title, Outcome::Encoded(Measurements { speedup: f64::NAN, ..input }));
        replace(&mut inputs, Cards, Outcome::Encoded(Measurements { candidate: &baseline[..3], ..input }));
        replace(&mut inputs, FourK, Outcome::Encoded(Measurements { peak_memory_ratio: Some(f64::INFINITY), ..input }));
        let bytes = MatchedBytes { baseline: 0, candidate: 1 };
        replace(&mut inputs, Alpha, Outcome::Encoded(Measurements { matched_bytes: Some(bytes), ..input }));
        let report = evaluate(&inputs);
        assert_eq!(report.verdict(), Verdict::Fail);
        assert!(report.reasons.contains(&Failure::InvalidSpeedup(Title)));
        assert!(report.reasons.contains(&Failure::InvalidCurve(Cards, CurveError::TooFewPoints)));
        assert!(report.reasons.contains(&Failure::InvalidPeakMemory(FourK)));
        assert!(report.reasons.contains(&Failure::InvalidBytes(Alpha)));
        assert_eq!(report.encoded.len(), 6);
    }
}
