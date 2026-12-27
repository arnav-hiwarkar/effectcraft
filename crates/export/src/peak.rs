//! Process-lifetime guard for a single Linux export. VmHWM retains peaks
//! between observations, including pages the allocator has already returned.

use std::sync::{Mutex, OnceLock, PoisonError};

use crate::{ExportError, Result, credits};

static GUARD: OnceLock<Mutex<Receipt>> = OnceLock::new();

/// Bounded history of frame-window budget decisions. A budget is a ceiling
/// on estimates, not a measurement of allocated or resident bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pressure {
    pub requests: u64,
    pub rss_limited: u64,
    pub last_request_bytes: Option<u64>,
    pub last_request_peak_kib: Option<u64>,
    pub first_contraction: Option<Contraction>,
}

/// First observed high-water mark leaving less room than the most recent
/// batch budget. This can happen after the window's owners have retired.
#[derive(Clone, Copy, Debug)]
pub struct Contraction {
    pub request: u64,
    pub budget_bytes: u64,
    pub peak_kib: u64,
}

/// Identify a missing observation independently of the error that ends the
/// export. A monitor exit means lost coverage even if /proc is readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    Startup,
    Admission,
    Render,
    Monitor,
    MonitorExit,
    Drain,
    ErrorReport,
}

#[derive(Clone, Copy, Debug)]
pub struct Loss {
    pub at: Checkpoint,
    pub prior_peak_kib: Option<u64>,
}

/// RSS values are in KiB, as reported in /proc/self/status.
#[derive(Clone, Copy, Debug)]
pub struct Receipt {
    pub system_peak_kib: u64,
    pub limit_kib: u64,
    pub peak_kib: Option<u64>,
    /// First breach, only if the limit was crossed before telemetry was lost.
    /// Later reads can raise the peak without rewriting the cause of a stop.
    pub first_excess_kib: Option<u64>,
    pub unavailable: bool,
    pub first_loss: Option<Loss>,
    /// Effective limit used for the frame window, before the one-frame floor.
    pub batch_budget_bytes: Option<u64>,
    pub pressure: Pressure,
}

impl Receipt {
    fn new(system_peak_kib: u64) -> Option<Self> {
        let limit_kib = system_peak_kib.checked_add(system_peak_kib / 5)?;
        (system_peak_kib > 0).then_some(Self {
            system_peak_kib,
            limit_kib,
            peak_kib: None,
            first_excess_kib: None,
            unavailable: false,
            first_loss: None,
            batch_budget_bytes: None,
            pressure: Pressure::default(),
        })
    }

    /// RSS ceiling for new credit grants before existing charges and other
    /// limits. Unavailable telemetry closes admission unconditionally.
    pub fn headroom(&self) -> u64 {
        // The initial progress event samples the process before admission.
        // Conservatively count even pages that have since been released.
        let peak = self.peak_kib.unwrap_or(self.limit_kib);
        let headroom = self.limit_kib.saturating_sub(peak).saturating_mul(1024);
        if self.unavailable { 0 } else { headroom }
    }

    fn batch_budget(&mut self, budget: u64) -> u64 {
        let limit = budget.min(self.headroom());
        let pressure = &mut self.pressure;
        pressure.requests = pressure.requests.saturating_add(1);
        pressure.last_request_bytes = Some(budget);
        pressure.last_request_peak_kib = self.peak_kib;
        // A closed gate on missing telemetry is not evidence of RSS pressure.
        if !self.unavailable && self.peak_kib.is_some() && limit < budget {
            pressure.rss_limited = pressure.rss_limited.saturating_add(1);
        }
        self.batch_budget_bytes = Some(limit);
        limit
    }

    fn sample(&mut self, reading: Option<u64>, at: Checkpoint, pool: &credits::Pool) -> Result<()> {
        let result = self.record(reading, at);
        // Update even on failure. The high-water mark and lost-telemetry
        // latch make this ceiling monotone after the first valid sample.
        pool.set_peak_room(self.headroom());
        result
    }

    fn record(&mut self, reading: Option<u64>, at: Checkpoint) -> Result<()> {
        if let Some(peak) = reading {
            self.peak_kib = self.peak_kib.max(Some(peak));
            if !self.unavailable
                && self.pressure.first_contraction.is_none()
                && let Some(budget_bytes) = self.batch_budget_bytes
                && self.headroom() < budget_bytes
            {
                self.pressure.first_contraction = Some(Contraction { request: self.pressure.requests, budget_bytes, peak_kib: peak });
            }
            if !self.unavailable && peak > self.limit_kib {
                self.first_excess_kib.get_or_insert(peak);
            }
        } else {
            self.first_loss.get_or_insert(Loss { at, prior_peak_kib: self.peak_kib });
            self.unavailable = true;
        }
        if let Some(peak) = self.first_excess_kib {
            return Err(ExportError::Unsupported(format!("process peak RSS {peak} KiB exceeds the {} KiB export limit", self.limit_kib)));
        }
        if self.unavailable {
            return Err(ExportError::Io("process peak RSS unavailable".into()));
        }
        Ok(())
    }
}

/// Arm once before opening the project. Reusing the process or resetting
/// the baseline between jobs would misattribute the high-water mark.
pub fn install(system_peak_kib: u64) -> Result<()> {
    let receipt = Receipt::new(system_peak_kib).ok_or_else(|| ExportError::Unsupported("invalid system allocator peak in KiB".into()))?;
    GUARD.set(Mutex::new(receipt)).map_err(|_| ExportError::Unsupported("process peak guard already installed".into()))?;
    credits::SHARED.set_peak_room(0);
    Ok(())
}

/// Fast presence check. No receipt lock or status read.
#[inline]
pub fn installed() -> bool {
    GUARD.get().is_some()
}

pub fn receipt() -> Option<Receipt> {
    GUARD.get().map(|guard| *guard.lock().unwrap_or_else(PoisonError::into_inner))
}

pub(crate) fn batch_budget(budget: u64) -> u64 {
    GUARD.get().map_or(budget, |guard| guard.lock().unwrap_or_else(PoisonError::into_inner).batch_budget(budget))
}

/// Sticky on both lost telemetry and excess. The CLI also calls this while
/// waiting for long batches, and again after joining the queue worker.
pub fn enforce() -> Result<()> {
    enforce_at(Checkpoint::Render)
}

pub fn enforce_at(at: Checkpoint) -> Result<()> {
    if let Some(guard) = GUARD.get() {
        let mut receipt = guard.lock().unwrap_or_else(PoisonError::into_inner);
        receipt.sample(read_peak(), at, &credits::SHARED)?;
    }
    Ok(())
}

/// A failed monitor cannot certify the interval it was meant to cover.
/// Use the same sticky failure and credit cutoff as a missing reading.
pub fn monitor_lost() {
    if let Some(guard) = GUARD.get() {
        let _ = guard.lock().unwrap_or_else(PoisonError::into_inner).sample(None, Checkpoint::MonitorExit, &credits::SHARED);
    }
}

pub fn read_peak() -> Option<u64> {
    parse_peak(std::fs::File::open("/proc/self/status").ok()?)
}

// Parse in fixed stack buffers to avoid growing the measured heap. Stop at the
// VmHWM record. Fields such as Name can contain arbitrary bytes, and Groups
// can span many reads. Never interpret a suffix of another line as a key.
fn parse_peak(mut status: impl std::io::Read) -> Option<u64> {
    let mut block = [0; 1024];
    let mut line = [0; 64];
    let mut used = 0;
    loop {
        let count = match status.read(&mut block) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) | Ok(0) => return None,
            Ok(n) => n,
        };
        for part in block[..count].split_inclusive(|&b| b == b'\n') {
            // Retain only the prefix of long unrelated lines. An overlong
            // VmHWM line cannot end in a retained newline and fails closed.
            let n = part.len().min(line.len() - used);
            line[used..used + n].copy_from_slice(&part[..n]);
            used += n;
            if part.ends_with(b"\n") {
                if let Some(value) = line[..used].strip_prefix(b"VmHWM:") {
                    let mut fields = std::str::from_utf8(value.strip_suffix(b"\n")?).ok()?.split_ascii_whitespace();
                    let peak = fields.next()?.parse::<u64>().ok()?;
                    return (peak > 0 && fields.next()? == "kB" && fields.next().is_none()).then_some(peak);
                }
                used = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Checkpoint, Receipt, parse_peak};

    #[test]
    fn a_receding_or_missing_peak_cannot_turn_a_refusal_into_a_pass() {
        let mut guard = Receipt::new(1003).unwrap();
        assert!(guard.record(Some(1203), Checkpoint::Render).is_ok());
        assert!(guard.record(Some(1204), Checkpoint::Render).is_err());
        assert!(guard.record(Some(900), Checkpoint::Render).is_err());
        assert_eq!(guard.peak_kib, Some(1204));
        let mut guard = Receipt::new(1003).unwrap();
        assert!(guard.record(None, Checkpoint::Render).is_err());
        assert!(guard.record(Some(900), Checkpoint::Render).is_err());
        assert!(Receipt::new(0).is_none());
        assert!(Receipt::new(u64::MAX).is_none());
    }

    #[test]
    fn cancellation_and_drain_keep_the_first_refusal_and_the_highest_reading() {
        let pool = crate::credits::Pool::new(usize::MAX);
        for (first, second) in [(Some(1300), None), (None, Some(1300))] {
            let mut guard = Receipt::new(1000).unwrap();
            let reason = guard.sample(first, Checkpoint::Render, &pool).unwrap_err().to_string();
            for reading in [second, Some(1500)] {
                assert_eq!(guard.sample(reading, Checkpoint::Drain, &pool).unwrap_err().to_string(), reason);
            }
            assert_eq!(guard.first_excess_kib, first);
            assert!(guard.unavailable);
            assert_eq!(guard.peak_kib, Some(1500));
            assert_eq!(guard.headroom(), 0);
        }
    }

    #[test]
    fn later_cleanup_peaks_cannot_rewrite_the_last_observation_before_loss() {
        for at in [Checkpoint::MonitorExit, Checkpoint::Drain] {
            let mut guard = Receipt::new(1000).unwrap();
            guard.record(Some(950), Checkpoint::Startup).unwrap();
            guard.record(Some(1070), Checkpoint::Render).unwrap();
            assert!(guard.record(None, at).is_err());
            assert!(guard.record(Some(1300), Checkpoint::ErrorReport).is_err());
            assert!(guard.record(None, Checkpoint::ErrorReport).is_err());
            let loss = guard.first_loss.unwrap();
            assert_eq!(loss.at, at);
            assert_eq!(loss.prior_peak_kib, Some(1070));
            assert_eq!(guard.peak_kib, Some(1300));
            assert!(guard.first_excess_kib.is_none());
            assert_eq!(guard.headroom(), 0);
        }
    }

    #[test]
    fn batch_headroom_can_only_narrow_the_existing_budget() {
        let mut guard = Receipt::new(1000).unwrap();
        guard.record(Some(1100), Checkpoint::Render).unwrap();
        assert_eq!(guard.batch_budget(50 * 1024), 50 * 1024);
        assert_eq!(guard.batch_budget(200 * 1024), 100 * 1024);
        guard.record(Some(1200), Checkpoint::Render).unwrap();
        assert_eq!(guard.batch_budget(u64::MAX), 0);
    }

    #[test]
    fn distinguish_an_admission_cut_from_later_pressure_across_multiple_windows() {
        let mut guard = Receipt::new(1000).unwrap();
        guard.record(Some(1000), Checkpoint::Render).unwrap();
        let first = guard.batch_budget(100 * 1024);
        guard.record(Some(1100), Checkpoint::Render).unwrap();
        assert!(guard.pressure.first_contraction.is_none());
        guard.record(Some(1101), Checkpoint::Render).unwrap();
        let smaller = guard.batch_budget(first);
        assert!(smaller < first);
        guard.record(Some(900), Checkpoint::Render).unwrap();
        assert_eq!(guard.headroom(), smaller);
        guard.record(Some(1200), Checkpoint::Render).unwrap();
        assert_eq!(guard.headroom(), 0);
        assert_eq!(guard.pressure.rss_limited, 1);
        assert_eq!(guard.pressure.requests, 2);
        assert_eq!(guard.pressure.last_request_peak_kib, Some(1101));
        let crossed = guard.pressure.first_contraction.unwrap();
        assert_eq!(crossed.request, 1);
        assert_eq!(crossed.budget_bytes, first);
        assert_eq!(crossed.peak_kib, 1101);
    }

    #[test]
    fn telemetry_loss_cuts_off_grants_without_inventing_memory_pressure() {
        let mut guard = Receipt::new(1000).unwrap();
        guard.record(Some(1000), Checkpoint::Render).unwrap();
        let first = guard.batch_budget(100 * 1024);
        assert!(guard.record(None, Checkpoint::Render).is_err());
        assert!(guard.record(Some(1200), Checkpoint::Render).is_err());
        assert_eq!(guard.batch_budget(first), 0);
        assert_eq!(guard.pressure.rss_limited, 0);
        assert!(guard.pressure.first_contraction.is_none());
    }

    #[test]
    fn falling_headroom_stops_extra_grants_without_revoking_live_work() {
        use crate::credits::{Pool, Stage};
        static POOL: Pool = Pool::new(usize::MAX);
        let mut guard = Receipt::new(1000).unwrap();
        let mut sample = |reading| guard.sample(reading, Checkpoint::Render, &POOL);
        let acquire = |bytes| POOL.acquire(&[(Stage::Mux, bytes)], usize::MAX);
        sample(Some(1100)).unwrap();
        let held = acquire(80 * 1024).unwrap();
        assert!(acquire(20 * 1024).is_some());
        assert!(acquire(20 * 1024 + 1).is_none());
        sample(Some(1199)).unwrap();
        assert!(acquire(1).is_none());
        drop(held);
        assert!(acquire(1024).is_some());
        assert!(sample(None).is_err());
        assert!(sample(Some(800)).is_err());
        assert!(acquire(1).is_none());
    }

    #[test]
    fn peak_survives_binary_names_long_fields_and_every_split_of_its_record() {
        use std::io::Read;

        let mut header = b"Name:\t\xff\nGroups: ".to_vec();
        header.extend(std::iter::repeat_n(b' ', 4096));
        header.extend_from_slice(b"VmHWM: 1 kB\n");
        let field = b"VmHWM:\t9988 kB\n";
        for cut in 0..=field.len() {
            let status = header.as_slice().chain(&field[..cut]).chain(&field[cut..]);
            assert_eq!(parse_peak(status), Some(9988));
        }
    }

    #[test]
    fn peak_requires_a_complete_line_even_if_the_prefix_looks_valid() {
        assert!(parse_peak(&b"VmHWM: 123 kB"[..]).is_none());
        let overlong = format!("VmHWM: 123 kB{}extra\n", " ".repeat(128));
        assert!(parse_peak(overlong.as_bytes()).is_none());
    }

    #[test]
    fn current_rss_and_unknown_units_are_never_used_as_a_peak() {
        assert_eq!(parse_peak(&b"VmRSS:\t12 kB\nVmHWM:\t  89 kB\n"[..]), Some(89));
        for status in ["VmRSS: 1 kB", "VmHWM: 0 kB", "VmHWM: 89", "VmHWM: 89 MB", "VmHWM: 89 kB extra"] {
            assert!(parse_peak(status.as_bytes()).is_none());
            assert!(parse_peak(format!("{status}\n").as_bytes()).is_none());
        }
    }
}
