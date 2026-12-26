//! Budget feedback advances in mux order. Each slot is read by one GOP and
//! replaced with the budget for the GOP DELAY places after it.

use super::{DELAY, PROBE};
use effectcraft_project::render_queue::OutputModule;

/// Quantiser step sizes double every six steps.
fn log_step(q: u8) -> f64 {
    (f64::from(q) - 4.0) / 6.0
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub q: u8,
    per_frame: f64,
    inter_scale: f64,
}

pub(super) struct Rate {
    nominal: f64,
    debt: f64,
    plans: [Plan; DELAY],
}

impl Rate {
    pub fn new(om: &OutputModule, fps: f64, w: u32, h: u32) -> Self {
        let nominal = f64::from(om.bitrate_kbps.max(50)) * 1000.0 / fps;
        let bpp = nominal / (f64::from(w) * f64::from(h));
        let q = (28.0 - 6.0 * (bpp / 0.08).log2()).round().clamp(10., 46.) as u8;
        let plan = Plan { q, per_frame: nominal, inter_scale: 1.0 };
        Self { nominal, debt: 0.0, plans: [plan; DELAY] }
    }

    pub fn plan(&self, g: u64) -> Plan {
        self.plans[g as usize % DELAY]
    }

    pub fn finish(&mut self, g: u64, len: u64, left: u64, result: Stats) {
        let slot = &mut self.plans[g as usize % DELAY];
        // Charge only the error against the assigned budget. Its correction
        // was already reserved when this GOP was planned.
        self.debt += result.bits - slot.per_frame * len as f64;
        if left == 0 {
            return;
        }
        let pay = (self.debt / left.min(3 * len) as f64).clamp(-self.nominal, 0.65 * self.nominal);
        self.debt -= pay * len.min(left) as f64;
        slot.per_frame = self.nominal - pay;
        slot.q = result.q;
        if result.inter > 0.0 {
            let ratio = (result.bits - result.key) / ((len - 1) as f64 * result.inter);
            slot.inter_scale = 0.5 * (slot.inter_scale + ratio.clamp(0.5, 2.0));
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Stats {
    pub q: u8,
    pub bits: f64,
    pub key: f64,
    pub inter: f64,
}

impl Plan {
    fn error(self, len: u64, probe: Stats) -> f64 {
        let inter = if len <= PROBE { 1.0 } else { self.inter_scale };
        let predicted = probe.key + (len - 1) as f64 * probe.inter * inter;
        (predicted / (self.per_frame * len as f64)).log2()
    }

    pub fn best(self, len: u64, trials: &[Stats]) -> u8 {
        // On flat shots the finest setting may still undershoot.
        if trials.iter().all(|&s| self.error(len, s) <= 0.) {
            return trials.iter().map(|s| s.q).min().unwrap_or(self.q);
        }
        let error = |s| self.error(len, s).abs();
        trials.iter().copied().min_by(|&a, &b| error(a).total_cmp(&error(b))).map_or(self.q, |s| s.q)
    }

    /// Start with bits = X / step. A second measurement gives a local
    /// log-log slope for each picture type, useful on noisy or flat shots.
    pub fn refine(self, len: u64, trials: &[Stats]) -> Option<u8> {
        let &last = trials.last()?;
        if trials.len() >= 4 || self.error(len, last).abs() < 0.08 {
            return None;
        }
        let mut lo = 1;
        let mut hi = 51;
        for &s in trials {
            if self.error(len, s) > 0.0 {
                lo = lo.max(s.q.checked_add(1)?);
            } else {
                hi = hi.min(s.q - 1);
            }
        }
        let x = log_step(last.q);
        let slope = |bits: fn(Stats) -> f64| {
            trials.iter().rev().nth(1).map_or(1., |&prev| {
                let dx = x - log_step(prev.q);
                ((bits(prev).max(1.) / bits(last).max(1.)).log2() / dx).clamp(0.3, 6.)
            })
        };
        let key = slope(|s| s.key);
        let inter = slope(|s| s.inter);
        (lo..=hi)
            .map(|q| {
                let dx = x - log_step(q);
                let estimate = Stats { key: last.key * (key * dx).exp2(), inter: last.inter * (inter * dx).exp2(), ..last };
                (q, self.error(len, estimate).abs())
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|p| p.0)
    }
}

/// What a group's pictures after its probe may take, and how it is kept to: the quantiser moves
/// once they are well off the plan. Depends on this group alone, whatever is encoded beside it.
pub(super) struct Budget {
    /// Bits for each picture that is left.
    each: f64,
    /// Bits saved so far.
    spare: f64,
    left: u64,
    /// Bits a picture takes at the present quantiser, of late.
    recent: f64,
    finest: u8,
}

impl Budget {
    pub fn new(plan: Plan, len: u64, done: u64, probe: Stats) -> Budget {
        let left = len.saturating_sub(done);
        let each = (plan.per_frame * len as f64 - probe.bits) / left.max(1) as f64;
        Budget { each: each.max(plan.per_frame * 0.1), spare: 0., left, recent: probe.inter, finest: probe.q.saturating_sub(6).max(1) }
    }

    /// A picture took `bits` at quantiser `q`: the one for the next, if it changes.
    pub fn spend(&mut self, bits: f64, q: u8) -> Option<u8> {
        self.left = self.left.saturating_sub(1);
        self.spare += self.each - bits;
        self.recent = 0.5 * (self.recent + bits);
        if self.left == 0 {
            return None;
        }
        // (spread over a few pictures, near the end too)
        let want = (self.each + self.spare / self.left.max(8) as f64).max(0.5 * self.each);
        let off = (self.recent.max(bits).max(1.) / want).log2();
        let step = if off > 0.4 {
            (6. * off).ceil().min(12.)
        } else if off < -0.8 {
            (3. * off).ceil().max(-2.)
        } else {
            return None;
        };
        let next = (f64::from(q) + step).clamp(f64::from(self.finest), 51.) as u8;
        self.recent *= (-(f64::from(next) - f64::from(q)) / 6.).exp2();
        (next != q).then_some(next)
    }
}
