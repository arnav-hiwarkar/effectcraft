//! Advisory planning for one idle video group. Never grants a cache hit.

use std::ops::Range;

use effectcraft_time::Tick;

use super::IdleForecast;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Check revision, age and action identity before using the candidate.
    ValidateCandidate,
    /// Request fresh preparation under the normal worker guards.
    Prepare,
    Skip,
}

/// Returns no recommendation unless EFFECTCRAFT_IDLE_REUSE=1.
/// Supply the full half-open sampling span in comp time and Project::dirty_spans
/// since the candidate was prepared. Pass None for no candidate or unknown damage.
/// Both durations refer to fresh preparation, excluding validation.
pub fn plan(group: Range<Tick>, dirty: Option<&[(Tick, Tick)]>, forecast: IdleForecast, estimate_ms: u64, idle_ms: u64) -> Option<Decision> {
    std::env::var_os("EFFECTCRAFT_IDLE_REUSE").is_some_and(|v| v == "1").then(|| decide(group, dirty, forecast, estimate_ms, idle_ms))
}

fn decide(group: Range<Tick>, dirty: Option<&[(Tick, Tick)]>, forecast: IdleForecast, estimate_ms: u64, idle_ms: u64) -> Decision {
    if group.is_empty() {
        return Decision::Skip;
    }
    if dirty.is_some_and(|spans| spans.iter().all(|&(start, end)| start < end && (end <= group.start || start >= group.end))) {
        return Decision::ValidateCandidate;
    }
    if estimate_ms > 0 && estimate_ms <= idle_ms && forecast.score_us().is_some_and(|score| score > 0) { Decision::Prepare } else { Decision::Skip }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: IdleForecast = IdleForecast { hit_per_mille: 750, saved_ms_on_hit: 2, wasted_ms_on_miss: 2 };

    #[test]
    fn adjacent_edits_preserve_candidate_but_one_tick_invalidates_it() {
        let group = Tick(-5)..Tick(5);
        let adjacent = [(Tick(5), Tick(9)), (Tick(-9), Tick(-5))];
        assert_eq!(decide(group.clone(), Some(&adjacent), GOOD, 4, 0), Decision::ValidateCandidate);
        for edit in [(Tick(-6), Tick(-4)), (Tick(4), Tick(6)), (Tick(0), Tick(1))] {
            assert_eq!(decide(group.clone(), Some(&[adjacent[0], edit]), GOOD, 4, 4), Decision::Prepare);
        }
    }

    #[test]
    fn unknown_or_malformed_damage_never_qualifies_for_reuse() {
        let group = Tick(0)..Tick(5);
        assert_eq!(decide(group.clone(), Some(&[]), GOOD, 1, 0), Decision::ValidateCandidate);
        assert_eq!(decide(group.clone(), None, GOOD, 1, 0), Decision::Skip);
        assert_eq!(decide(group, Some(&[(Tick(9), Tick(8))]), GOOD, 1, 0), Decision::Skip);
        assert_eq!(decide(Tick(0)..Tick(0), Some(&[]), GOOD, 1, 1), Decision::Skip);
    }

    #[test]
    fn last_tick_overlap_uses_the_full_width_forecast() {
        let end = Tick(i64::MAX);
        let last = Tick(i64::MAX - 1);
        let edit = [(last, end)];
        let plan = |hit_per_mille| {
            let forecast = IdleForecast { hit_per_mille, saved_ms_on_hit: u64::MAX, wasted_ms_on_miss: u64::MAX };
            decide(Tick(i64::MIN)..end, Some(&edit), forecast, u64::MAX, u64::MAX)
        };
        assert_eq!(plan(501), Decision::Prepare);
        assert_eq!(plan(499), Decision::Skip);
        assert_eq!(decide(end..last, Some(&[]), GOOD, 1, 1), Decision::Skip);
    }

    #[test]
    fn fresh_work_needs_positive_benefit_and_a_known_cost_within_budget() {
        let fresh = |forecast, cost| decide(Tick(0)..Tick(1), None, forecast, cost, 4);
        assert_eq!(fresh(GOOD, 4), Decision::Prepare);
        assert_eq!(fresh(GOOD, 5), Decision::Skip);
        assert_eq!(fresh(GOOD, 0), Decision::Skip);
        assert_eq!(fresh(IdleForecast { hit_per_mille: 500, ..GOOD }, 4), Decision::Skip);
        assert_eq!(fresh(IdleForecast { hit_per_mille: 1001, ..GOOD }, 4), Decision::Skip);
    }
}
