//! Search measured software AV1 trials. No inference across encoders or models.
//! See the target_quality example for sampling, decoding and full verification.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipe {
    pub preset: u8,
    pub crf: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scores {
    pub mean: f64,
    /// Nearest-rank fifth percentile.
    pub p05: f64,
    /// Mean of the lowest ceil(N / 20) scores, including at least one frame.
    pub worst_five: f64,
}

impl Scores {
    /// Supply every frame once. Pooling is order-independent and reorders the slice.
    pub fn pool(frames: &mut [f64]) -> Option<Self> {
        if frames.is_empty() || frames.iter().any(|x| !(0.0..=100.0).contains(x)) {
            return None;
        }
        let mean = frames.iter().sum::<f64>() / frames.len() as f64;
        let count = frames.len().div_ceil(20);
        let (_, &mut p05, _) = frames.select_nth_unstable_by(count - 1, f64::total_cmp);
        let worst_five = frames[..count].iter().sum::<f64>() / count as f64;
        Some(Self { mean, p05, worst_five })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Target {
    mean: f64,
    tail: f64,
}

impl Target {
    pub fn new(mean: f64, tail: f64) -> Option<Self> {
        ((0.0..=100.0).contains(&mean) && (0.0..=mean).contains(&tail)).then_some(Self { mean, tail })
    }

    fn margin(self, shots: &[Scores]) -> f64 {
        shots.iter().map(|s| (s.mean - self.mean).min(s.worst_five - self.tail)).fold(f64::INFINITY, f64::min)
    }

    pub fn meets(self, scores: Scores) -> bool {
        scores.mean >= self.mean && scores.worst_five >= self.tail
    }
}

#[derive(Debug)]
pub struct Measurement {
    /// One complete score per shot, in the same order for every recipe.
    pub shots: Vec<Scores>,
    /// Time spent encoding, excluding decoding and scoring.
    pub encode: Duration,
    pub bytes: u64,
}

/// A single measured failure is sufficient to reject a recipe. Only a
/// complete measurement can win or supply an exact interpolation margin.
#[derive(Debug)]
pub enum Probe {
    Complete(Measurement),
    FailedShot(Scores),
}

#[derive(Debug)]
pub struct Pick {
    pub recipe: Recipe,
    pub sample: Measurement,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError<E> {
    #[error("probe failed: {0}")]
    Probe(E),
    #[error("missing, malformed or inconsistent sample measurement")]
    Incomplete,
    #[error("no measured sample meets every shot floor")]
    NoMatch,
}

/// Two anchors per preset, plus at most one interpolated probe for a
/// crossing. Never promote an interpolated score. Evaluate both anchors even
/// if the cheaper one passes, since quality and time can be nonmonotone.
pub fn search<E>(target: Target, shots: usize, mut probe: impl FnMut(Recipe) -> Result<Probe, E>) -> Result<Pick, SearchError<E>> {
    if shots == 0 {
        return Err(SearchError::Incomplete);
    }
    let mut best: Option<Pick> = None;
    let mut measure = |recipe: Recipe| {
        let sample = match probe(recipe).map_err(SearchError::Probe)? {
            Probe::Complete(sample) => sample,
            Probe::FailedShot(scores) if valid(&scores) && !target.meets(scores) => return Ok(None),
            Probe::FailedShot(_) => return Err(SearchError::Incomplete),
        };
        if sample.shots.len() != shots || sample.encode.is_zero() || sample.bytes == 0 || !sample.shots.iter().all(valid) {
            return Err(SearchError::Incomplete);
        }
        let margin = target.margin(&sample.shots);
        if margin >= 0.0 && best.as_ref().is_none_or(|p| (sample.encode, sample.bytes) < (p.sample.encode, p.sample.bytes)) {
            best = Some(Pick { recipe, sample });
        }
        Ok(Some(margin))
    };
    for preset in [10, 8, 6] {
        let a = measure(Recipe { preset, crf: 24 })?;
        let b = measure(Recipe { preset, crf: 36 })?;
        if a.is_some_and(|v| v >= 0.0) != b.is_some_and(|v| v >= 0.0) {
            let crf = match (a, b) {
                (Some(a), Some(b)) => (24.0 + 12.0 * a / (a - b)).round().clamp(25.0, 35.0) as u8,
                // A failed prefix only bounds the unknown minimum from above.
                _ => 30,
            };
            let _ = measure(Recipe { preset, crf })?;
        }
    }
    best.ok_or(SearchError::NoMatch)
}

fn valid(scores: &Scores) -> bool {
    [scores.mean, scores.p05, scores.worst_five].iter().all(|v| (0.0..=100.0).contains(v))
        && scores.worst_five <= scores.p05 + 1e-9
        && scores.worst_five <= scores.mean + 1e-9
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error("full measurement is incomplete")]
    Incomplete,
    #[error("full movie or a shot missed a quality floor")]
    Quality,
    #[error("a shot prediction missed its full mean by over 1.5 points")]
    Prediction,
    #[error("search exceeded 15% of saved encode time or saved no time")]
    SearchCost,
    #[error("verification exhausted remaining savings")]
    TotalCost,
}

impl Pick {
    /// The baseline must be an independently timed full encode in the same
    /// regime. Elapsed includes sample selection through full verification.
    pub fn verify(
        &self,
        target: Target,
        movie: Scores,
        full: &Measurement,
        baseline: Duration,
        search: Duration,
        elapsed: Duration,
    ) -> Result<(), Rejection> {
        if full.shots.is_empty()
            || self.sample.shots.len() != full.shots.len()
            || !full.shots.iter().chain(&self.sample.shots).all(valid)
            || !valid(&movie)
            || self.sample.encode.is_zero()
            || self.sample.bytes == 0
            || full.encode.is_zero()
            || full.bytes == 0
            || elapsed < search.saturating_add(full.encode)
        {
            return Err(Rejection::Incomplete);
        }
        if !target.meets(movie) || full.shots.iter().chain(&self.sample.shots).any(|&s| !target.meets(s)) {
            return Err(Rejection::Quality);
        }
        if self.sample.shots.iter().zip(&full.shots).any(|(a, b)| (a.mean - b.mean).abs() > 1.5) {
            return Err(Rejection::Prediction);
        }
        let saved = baseline.saturating_sub(full.encode);
        if saved.is_zero() || search.as_nanos() * 100 > saved.as_nanos() * 15 {
            return Err(Rejection::SearchCost);
        }
        if elapsed >= baseline {
            return Err(Rejection::TotalCost);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
