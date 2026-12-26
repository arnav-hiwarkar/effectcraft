use std::time::Duration;

use super::{Measurement, Pick, Probe, Recipe, Rejection, Scores, SearchError, Target, search};

fn score(value: f64) -> Scores {
    Scores { mean: value, p05: value, worst_five: value }
}

fn measured(shots: Vec<Scores>, seconds: u64) -> Measurement {
    Measurement { shots, encode: Duration::from_secs(seconds), bytes: 100 }
}

#[test]
fn tail_catches_one_bad_frame_even_when_percentile_and_mean_pass() {
    let mut frames = [98.0; 21];
    frames[20] = 70.0;
    let pooled = Scores::pool(&mut frames).unwrap();
    assert!(pooled.mean > 95.0 && pooled.p05 > 95.0);
    assert!(!Target::new(95.0, 90.0).unwrap().meets(pooled));
    frames[0] = f64::NAN;
    assert!(Scores::pool(&mut frames).is_none());
}

#[test]
fn failed_prefix_can_trigger_a_probe_but_only_complete_measurements_can_win() {
    let target = Target::new(95.0, 90.0).unwrap();
    let pick = search::<()>(target, 2, |recipe| {
        let probe = match recipe.crf {
            36 => Probe::FailedShot(score(80.0)),
            30 if recipe.preset == 8 => Probe::Complete(measured(vec![score(96.0), score(95.0)], 2)),
            30 => Probe::Complete(measured(vec![score(100.0), score(94.0)], 1)),
            _ => Probe::Complete(measured(vec![score(99.0), score(99.0)], 4)),
        };
        Ok(probe)
    })
    .unwrap();
    assert_eq!(pick.recipe, Recipe { preset: 8, crf: 30 });
    for bad in [Probe::FailedShot(score(99.0)), Probe::Complete(measured(vec![score(100.0)], 1))] {
        let mut once = Some(bad);
        assert!(matches!(search::<()>(target, 2, |_| Ok(once.take().unwrap())), Err(SearchError::Incomplete)));
    }
}

#[test]
fn interpolation_is_a_probe_even_for_inverted_anchors() {
    let target = Target::new(95.0, 90.0).unwrap();
    let pick = search::<()>(target, 1, |recipe| {
        let (quality, seconds) = match recipe.crf {
            24 => (94.0, 1),
            36 => (97.0, 5),
            // The interpolated point misses despite the linear prediction.
            _ => (92.0, 2),
        };
        Ok(Probe::Complete(measured(vec![score(quality)], seconds)))
    })
    .unwrap();
    assert_eq!(pick.recipe.crf, 36);
}

#[test]
fn verification_keeps_local_misses_and_separate_cost_limits() {
    let target = Target::new(95.0, 90.0).unwrap();
    let pick = Pick { recipe: Recipe { preset: 8, crf: 30 }, sample: measured(vec![score(97.0), score(97.0)], 1) };
    let verify = |second, search, elapsed| {
        let full = measured(vec![score(97.0), score(second)], 20);
        pick.verify(target, score(96.0), &full, Duration::from_secs(100), Duration::from_secs(search), Duration::from_secs(elapsed))
    };
    assert_eq!(verify(96.0, 12, 40), Ok(()));
    assert_eq!(verify(94.0, 12, 40), Err(Rejection::Quality));
    assert_eq!(verify(95.0, 12, 40), Err(Rejection::Prediction));
    assert_eq!(verify(96.0, 13, 40), Err(Rejection::SearchCost));
    assert_eq!(verify(96.0, 12, 100), Err(Rejection::TotalCost));
}
