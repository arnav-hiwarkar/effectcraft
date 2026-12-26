//! Discrete whole-movie rate/distortion points. No preset ordering assumption.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub slot: usize,
    pub distortion: u128,
    pub bits: u64,
    pub cost: Duration,
    pub expires: Instant,
}

/// An empty or stale ladder is different from a valid ladder whose cheapest
/// point misses the deadline. Reprice against one clock after all forecasts.
pub(crate) fn select(points: &[Point], now: Instant, remaining: Duration, original: usize) -> Result<Point, Option<Duration>> {
    let valid = points.iter().filter(|p| p.expires > now && !p.cost.is_zero() && p.bits > 0);
    valid
        .clone()
        .filter(|p| p.cost <= remaining)
        .min_by_key(|p| (p.distortion, p.bits, p.cost, p.slot != original, p.slot))
        .copied()
        .ok_or_else(|| valid.map(|p| p.cost).min())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(slot: usize, distortion: u128, bits: u64, ms: u64) -> Point {
        Point { slot, distortion, bits, cost: Duration::from_millis(ms), expires: Instant::now() + Duration::from_secs(60) }
    }

    #[test]
    fn content_can_reverse_the_ladder_and_tight_deadlines_change_the_choice() {
        let now = Instant::now();
        let wide = Duration::from_millis(100);
        let tight = wide / 2;
        let mut ladder = [point(0, 20, 100, 30), point(1, 15, 100, 50), point(2, 10, 100, 80)];
        assert_eq!(select(&ladder, now, wide, 1).unwrap().slot, 2);
        assert_eq!(select(&ladder, now, tight, 1).unwrap().slot, 1);
        ladder[0].distortion = 9;
        assert_eq!(select(&ladder, now, wide, 1).unwrap().slot, 0);
        assert_eq!(select(&ladder, now, Duration::ZERO, 1).unwrap_err(), Some(ladder[0].cost));
        ladder.iter_mut().for_each(|p| p.expires = now);
        assert_eq!(select(&ladder, now, wide, 1).unwrap_err(), None);
    }

    #[test]
    fn equal_quality_never_buys_a_slower_larger_movie() {
        let now = Instant::now();
        for bits in [1, 2, u64::MAX] {
            for ms in 1..=3 {
                for loss in [0, 1, u128::MAX] {
                    let a = point(0, loss, bits, ms);
                    let b = point(1, 1, 2, 2);
                    let c = point(2, 1, 3, 3);
                    for order in [[a, b, c], [c, a, b], [b, c, a]] {
                        for budget in (1..=3).map(Duration::from_millis) {
                            let Ok(pick) = select(&order, now, budget, 2) else {
                                assert!(order.iter().all(|p| p.cost > budget));
                                continue;
                            };
                            assert!(pick.cost <= budget);
                            for other in order.iter().filter(|p| p.cost <= budget) {
                                assert!(other.distortion >= pick.distortion);
                                if other.distortion == pick.distortion {
                                    assert!(other.bits >= pick.bits);
                                    assert!(other.bits != pick.bits || other.cost >= pick.cost);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn preserve_original_only_on_a_true_tie_and_discard_expired_savings() {
        let now = Instant::now();
        let mut ladder = [point(0, 10, 30, 20), point(1, 10, 30, 20), point(2, 10, 29, 10)];
        ladder[2].expires = now;
        assert_eq!(select(&ladder, now, Duration::MAX, 1).unwrap().slot, 1);
        ladder[0].cost /= 2;
        assert_eq!(select(&ladder, now, Duration::MAX, 1).unwrap().slot, 0);
    }
}
