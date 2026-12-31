//! Timing sufficiency for one Auto calibration key. Even a consistently slow
//! result can be conclusive. Speed, quality and live device checks still apply.

use std::ffi::OsStr;
use std::time::Duration;

// Match the five independent software/Auto ABBA blocks in hardware_auto.py.
const MIN_BLOCKS: usize = 5;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_RELATIVE_STD_DEV: f64 = 0.10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Sufficient,
    ReprobeStale,
    ReprobeTooFewBlocks,
    ReprobeInvalidSpeedup,
    ReprobeUnstable,
}

/// Supply one software/Auto speed ratio per complete block and the age of the
/// oldest block. Use `None` for an unknown age or a clock that went backwards.
/// Require at least five blocks within 30 days and a sample standard deviation
/// no greater than 10% of the mean across all supplied blocks.
/// Returns no recommendation unless `EFFECTCRAFT_HWENC_CALIBRATION=1`.
pub fn plan(block_speedups: &[f64], age: Option<Duration>) -> Option<Decision> {
    decide(std::env::var_os("EFFECTCRAFT_HWENC_CALIBRATION").as_deref(), block_speedups, age)
}

fn decide(flag: Option<&OsStr>, blocks: &[f64], age: Option<Duration>) -> Option<Decision> {
    if flag != Some(OsStr::new("1")) {
        return None;
    }
    if age.is_none_or(|age| age > MAX_AGE) {
        return Some(Decision::ReprobeStale);
    }
    if blocks.len() < MIN_BLOCKS {
        return Some(Decision::ReprobeTooFewBlocks);
    }
    if blocks.iter().any(|&x| !x.is_finite() || x <= 0.0) {
        return Some(Decision::ReprobeInvalidSpeedup);
    }

    // Normalizing before summing keeps even extreme finite ratios from
    // overflowing. The sample standard deviation and mean scale together.
    let scale = blocks.iter().copied().fold(0.0, f64::max);
    let n = blocks.len() as f64;
    let mean = blocks.iter().map(|&x| x / scale).sum::<f64>() / n;
    let variance = blocks.iter().map(|&x| (x / scale - mean).powi(2)).sum::<f64>() / (n - 1.0);
    Some(if variance.sqrt() <= MAX_RELATIVE_STD_DEV * mean { Decision::Sufficient } else { Decision::ReprobeUnstable })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assess(blocks: &[f64], age: Option<Duration>) -> Option<Decision> {
        decide(Some(OsStr::new("1")), blocks, age)
    }

    #[test]
    fn only_explicit_opt_in_returns_a_plan() {
        for flag in [None, Some(OsStr::new("0")), Some(OsStr::new("true"))] {
            assert_eq!(decide(flag, &[2.0; MIN_BLOCKS], Some(Duration::ZERO)), None);
        }
    }

    #[test]
    fn stable_blocks_need_a_complete_fresh_batch() {
        let blocks = [1.98, 2.0, 2.02, 1.99, 2.01];
        assert_eq!(assess(&blocks[..4], Some(Duration::ZERO)), Some(Decision::ReprobeTooFewBlocks));
        assert_eq!(assess(&blocks, Some(MAX_AGE)), Some(Decision::Sufficient));
        assert_eq!(assess(&blocks, Some(MAX_AGE + Duration::from_nanos(1))), Some(Decision::ReprobeStale));
        assert_eq!(assess(&blocks, None), Some(Decision::ReprobeStale));
    }

    #[test]
    fn relative_scatter_counts_even_after_five_stable_blocks() {
        let fresh = Some(Duration::ZERO);
        assert_eq!(assess(&[0.5; MIN_BLOCKS], fresh), Some(Decision::Sufficient));
        // Population deviation would incorrectly put this small sample below 10%.
        assert_eq!(assess(&[1.0, 1.0, 1.0, 1.0, 1.25], fresh), Some(Decision::ReprobeUnstable));
        assert_eq!(assess(&[0.5, 0.5, 0.5, 0.5, 0.5, 0.8], fresh), Some(Decision::ReprobeUnstable));
        assert_eq!(assess(&[5.0, 5.0, 5.0, 5.0, 5.0, 5.3], fresh), Some(Decision::Sufficient));
    }

    #[test]
    fn scatter_limit_is_inclusive_even_for_subnormal_ratios() {
        let fresh = Some(Duration::ZERO);
        // Mean 10, sample deviation 1. Scaling by the smallest positive
        // subnormal preserves the ratio but would underflow raw squares.
        let boundary = [9.0, 9.0, 10.0, 11.0, 11.0];
        assert_eq!(assess(&boundary, fresh), Some(Decision::Sufficient));
        let mut tiny = boundary.map(|x| x * f64::from_bits(1));
        assert_eq!(assess(&tiny, fresh), Some(Decision::Sufficient));

        let mut above = boundary;
        above[4] = above[4].next_up();
        assert_eq!(assess(&above, fresh), Some(Decision::ReprobeUnstable));
        tiny[4] = tiny[4].next_up();
        assert_eq!(assess(&tiny, fresh), Some(Decision::ReprobeUnstable));
    }

    #[test]
    fn invalid_or_extreme_ratios_cannot_mask_variance() {
        let mut blocks = [f64::MAX; MIN_BLOCKS];
        let fresh = Some(Duration::ZERO);
        assert_eq!(assess(&blocks, fresh), Some(Decision::Sufficient));
        blocks[0] = 1.0;
        assert_eq!(assess(&blocks, fresh), Some(Decision::ReprobeUnstable));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            blocks[0] = bad;
            assert_eq!(assess(&blocks, fresh), Some(Decision::ReprobeInvalidSpeedup));
        }
    }
}
