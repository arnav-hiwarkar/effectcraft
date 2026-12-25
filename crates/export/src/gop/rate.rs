//! Budget feedback advances in mux order. Each slot is read by one GOP and
//! replaced with the budget for the GOP DELAY places after it.

use super::{DELAY, PROBE};
use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, WebmVideoCodec};

#[derive(Clone, Copy)]
enum Scale {
    Hevc,
    Av1 { ten: bool },
    Vp9,
}

impl Scale {
    fn log_step(self, q: u8) -> f64 {
        if matches!(self, Self::Hevc) {
            return (f64::from(q) - 4.0) / 6.0;
        }
        // AV1 and VP9 AC steps grow roughly linearly through index 95,
        // then exponentially. Interpolate in log space on the steep part.
        if q <= 95 {
            let step = if matches!(self, Self::Av1 { ten: true }) {
                let x = f64::from(q);
                (7.0 + 2.5 * x + 0.03 * x * x).min(4.4 * x - 16.0).max(7.0 + 2.5 * x) / 4.0
            } else {
                f64::from(q) + 7.0
            };
            return step.log2();
        }
        let steps: [f64; 6] = [102., 174., 300., 540., 988., 1828.];
        let i = usize::from(q - 96) / 32;
        let t = f64::from(q - 95) / 32.0 - i as f64;
        steps[i].log2() * (1.0 - t) + steps[i + 1].log2() * t
    }
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    scale: Scale,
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
        let scale = match om.format {
            OutputFormat::Hevc => Scale::Hevc,
            OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => Scale::Vp9,
            _ => Scale::Av1 { ten: om.codec.profile == CodecProfile::Main10 },
        };
        let nominal = f64::from(om.bitrate_kbps.max(50)) * 1000.0 / fps;
        let bpp = nominal / (f64::from(w) * f64::from(h));
        let q = match scale {
            Scale::Hevc => (28.0 - 6.0 * (bpp / 0.08).log2()).round().clamp(10., 46.) as u8,
            _ => 3 * ((110.0 - 40.0 * (bpp / 0.1).log2()) / 3.).round().clamp(7., 77.) as u8,
        };
        let plan = Plan { scale, q, per_frame: nominal, inter_scale: 1.0 };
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
        let mut hi = if matches!(self.scale, Scale::Hevc) { 51 } else { 255 };
        for &s in trials {
            if self.error(len, s) > 0.0 {
                lo = lo.max(s.q.checked_add(1)?);
            } else {
                hi = hi.min(s.q - 1);
            }
        }
        let x = self.scale.log_step(last.q);
        let slope = |bits: fn(Stats) -> f64| {
            trials.iter().rev().nth(1).map_or(1., |&prev| {
                let dx = x - self.scale.log_step(prev.q);
                ((bits(prev).max(1.) / bits(last).max(1.)).log2() / dx).clamp(0.3, 6.)
            })
        };
        let key = slope(|s| s.key);
        let inter = slope(|s| s.inter);
        // VP9's quality slider exposes every third AC index.
        (lo..=hi)
            .filter(|q| !matches!(self.scale, Scale::Vp9) || q.is_multiple_of(3))
            .map(|q| {
                let dx = x - self.scale.log_step(q);
                let estimate = Stats { key: last.key * (key * dx).exp2(), inter: last.inter * (inter * dx).exp2(), ..last };
                (q, self.error(len, estimate).abs())
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|p| p.0)
    }
}
