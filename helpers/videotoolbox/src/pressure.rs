//! Measure one live session. A deeper reply window is a trial, never
//! permission to exceed the delay advertised to the host at open.
use crate::queue::Queue;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Default)]
pub struct Wait {
    pub prefix: bool,
    pub full: bool,
    pub pool: Duration,
    pub submit: Duration,
    pub forced: Option<Duration>,
}

#[derive(Default)]
struct Window {
    frames: u64,
    completed: u64,
    elapsed: Duration,
    forced: u64,
    blocked: Duration,
}

pub struct Pressure {
    ceiling: Queue,
    target: Queue,
    warming: u64,
    window: Window,
    // A candidate must beat its own immediately preceding reference.
    reference: Option<(Queue, u64)>,
    settled: bool,
    windows: u64,
    sampled_depth: u64,
    previous_rate: u64,
    sampled_rate: u64,
    peak: u64,
    forced: u64,
    blocked: Duration,
    prefixes: u64,
    full: u64,
    pool: Duration,
    submit: Duration,
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl Pressure {
    pub fn new(ceiling: Queue) -> Self {
        let auto = matches!(ceiling, Queue::Auto(_));
        Self {
            ceiling,
            target: if auto { Queue::Fixed(1) } else { ceiling },
            warming: ceiling.delay(),
            window: Window::default(),
            reference: None,
            settled: !auto || ceiling.delay() == 1,
            windows: 0,
            sampled_depth: 0,
            previous_rate: 0,
            sampled_rate: 0,
            peak: 0,
            forced: 0,
            blocked: Duration::ZERO,
            prefixes: 0,
            full: 0,
            pool: Duration::ZERO,
            submit: Duration::ZERO,
        }
    }

    pub fn target(&self) -> Queue {
        self.target
    }

    /// Called after successful non-initial submissions. Count validated
    /// outputs rather than inputs so filling the queue cannot buy a win.
    pub fn observe(&mut self, elapsed: Duration, completed: u64, pending: u64, wait: Wait) {
        self.peak = self.peak.max(pending);
        self.prefixes += u64::from(wait.prefix);
        self.full += u64::from(wait.full);
        self.pool = self.pool.saturating_add(wait.pool);
        self.submit = self.submit.saturating_add(wait.submit);
        let forced = u64::from(wait.forced.is_some());
        let blocked = wait.forced.unwrap_or_default();
        self.forced += forced;
        self.blocked = self.blocked.saturating_add(blocked);
        if self.settled {
            return;
        }
        if wait.prefix || wait.full {
            // No evidence that more in-flight pictures help under memory pressure.
            if let Some((depth, _)) = self.reference.take() {
                self.target = depth;
            }
            self.settled = true;
            return;
        }
        if self.warming != 0 {
            self.warming -= 1;
            return;
        }
        let w = &mut self.window;
        w.frames += 1;
        w.completed += completed;
        w.elapsed = w.elapsed.saturating_add(elapsed);
        w.forced += forced;
        w.blocked = w.blocked.saturating_add(blocked);
        if w.frames < 32 {
            return;
        }
        let w = std::mem::take(w);
        // Cap output by arrivals so emptying a backlog cannot buy a win
        // either. At most 32 pictures contribute to the milli-fps numerator.
        let rate = (w.completed.min(w.frames) * 1_000_000_000_000).checked_div(nanos(w.elapsed)).unwrap_or(0);
        self.windows += 1;
        self.sampled_depth = self.target.delay();
        self.sampled_rate = rate;
        self.previous_rate = self.reference.map_or(0, |(_, rate)| rate);
        if let Some((depth, baseline)) = self.reference.take() {
            if rate * 100 < baseline * 105 {
                self.target = depth;
                self.settled = true;
                return;
            }
        }
        if self.target.delay() == self.ceiling.delay() {
            self.settled = true;
        } else if rate > 0 && w.forced * 4 >= w.frames && w.blocked.saturating_mul(8) >= w.elapsed {
            self.reference = Some((self.target, rate));
            self.target = Queue::Fixed((self.target.delay() * 2).min(self.ceiling.delay()) as u8);
            self.warming = self.ceiling.delay();
        }
    }

    pub fn receipt(&self, tail: u64, drain: Duration) -> Value {
        json!({
            "auto": matches!(self.ceiling, Queue::Auto(_)), "cap": self.ceiling.delay(),
            "target": self.target.delay(), "trial": self.reference.is_some(), "peak": self.peak,
            "forced": self.forced, "forced_ns": nanos(self.blocked), "submit_ns": nanos(self.submit),
            "pool_prefix": self.prefixes, "pool_full": self.full, "pool_ns": nanos(self.pool),
            "tail": tail, "drain_ns": nanos(drain), "windows": self.windows,
            "sampled_depth": self.sampled_depth, "sampled_mfps": self.sampled_rate,
            "baseline_mfps": self.previous_rate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(p: &mut Pressure, step: u64, wait: u64) {
        let depth = p.target().delay();
        for _ in 0..(p.warming + 32) {
            let forced = (wait != 0).then(|| Duration::from_millis(wait));
            p.observe(Duration::from_millis(step), 1, depth, Wait { forced, ..Wait::default() });
        }
    }

    #[test]
    fn only_exposed_stalls_earn_a_trial_and_a_plateau_reverts_it() {
        let mut p = Pressure::new(Queue::parse(Some("auto")).unwrap());
        let start = p.target().delay();
        window(&mut p, 10, 0);
        window(&mut p, 10, 1);
        assert_eq!(p.target().delay(), start);
        window(&mut p, 10, 4);
        let faster = p.target().delay();
        assert!(faster > start);
        window(&mut p, 6, 2);
        assert!(p.target().delay() > faster);
        window(&mut p, 6, 2);
        assert_eq!(p.target().delay(), faster);
        window(&mut p, 6, 5);
        assert_eq!(p.target().delay(), faster);
        let report = p.receipt(1, Duration::from_millis(2));
        assert_eq!(report["trial"], false);
        assert_eq!(report["baseline_mfps"], report["sampled_mfps"]);
        assert!(report["peak"].as_u64().unwrap() > faster);
    }

    #[test]
    fn draining_a_backlog_does_not_fake_a_faster_device() {
        let mut p = Pressure::new(Queue::parse(Some("auto")).unwrap());
        window(&mut p, 8, 4);
        window(&mut p, 6, 3);
        let candidate = p.target().delay();
        for _ in 0..p.warming {
            p.observe(Duration::from_millis(6), 1, candidate, Wait::default());
        }
        for i in 0..32 {
            // Same cadence as the reference, plus two previously held callbacks.
            let completed = if i == 0 { 3 } else { 1 };
            p.observe(Duration::from_millis(6), completed, candidate - 2, Wait::default());
        }
        assert!(p.target().delay() < candidate);
    }

    #[test]
    fn active_bytes_bound_auto_and_explicit_depth_remains_fixed() {
        let auto = Queue::parse(Some("auto")).unwrap();
        let frame = 3840 * 2160 * 3;
        let cap = auto.for_picture(frame).unwrap();
        assert!(cap.delay() < auto.for_picture(frame / 2).unwrap().delay());
        assert!((cap.delay() + 1) * frame as u64 <= 128 << 20);
        assert!(auto.for_picture(8192 * 8192 * 3).is_err());
        for policy in [cap, Queue::parse(Some("3")).unwrap()] {
            let mut p = Pressure::new(policy);
            for step in [32, 16, 8, 4, 2] {
                window(&mut p, step, step / 2);
                assert!(p.target().delay() <= policy.delay());
            }
            assert_eq!(p.target().delay(), policy.delay());
        }
    }

    #[test]
    fn pool_pressure_ends_an_unproven_trial_even_during_warmup() {
        let mut p = Pressure::new(Queue::parse(Some("auto")).unwrap());
        let original = p.target().delay();
        window(&mut p, 10, 5);
        assert!(p.target().delay() > original);
        assert_eq!(p.receipt(0, Duration::ZERO)["trial"], true);
        let pool = Duration::from_millis(2);
        p.observe(pool, 2, 0, Wait { prefix: true, full: true, pool, ..Wait::default() });
        window(&mut p, 10, 5);
        assert_eq!(p.target().delay(), original);
        let report = p.receipt(0, Duration::ZERO);
        assert_eq!(report["pool_prefix"], 1);
        assert_eq!(report["pool_full"], 1);
        assert_eq!(report["pool_ns"], nanos(pool));
    }
}
