//! Process-lifetime guard for a single Linux export. VmHWM retains peaks
//! between observations, including pages the allocator has already returned.

use std::sync::{Mutex, OnceLock, PoisonError};

use crate::{ExportError, Result};

static GUARD: OnceLock<Guard> = OnceLock::new();

/// All values in KiB, as reported in /proc/self/status.
#[derive(Clone, Copy, Debug)]
pub struct Receipt {
    pub system_peak_kib: u64,
    pub limit_kib: u64,
    pub peak_kib: Option<u64>,
    pub unavailable: bool,
}

impl Receipt {
    fn new(system_peak_kib: u64) -> Option<Self> {
        let limit_kib = system_peak_kib.checked_add(system_peak_kib / 5)?;
        (system_peak_kib > 0).then_some(Self { system_peak_kib, limit_kib, peak_kib: None, unavailable: false })
    }

    fn record(&mut self, reading: Option<u64>) -> Result<()> {
        if let Some(peak) = reading {
            self.peak_kib = self.peak_kib.max(Some(peak));
        } else {
            self.unavailable = true;
        }
        if self.unavailable {
            return Err(ExportError::Io("process peak RSS unavailable".into()));
        }
        if let Some(peak) = self.peak_kib
            && peak > self.limit_kib
        {
            return Err(ExportError::Unsupported(format!("process peak RSS {peak} KiB exceeds the {} KiB export limit", self.limit_kib)));
        }
        Ok(())
    }
}

struct Guard(Mutex<Receipt>);

/// Arm once before opening the project. Reusing the process or resetting
/// the baseline between jobs would misattribute the high-water mark.
pub fn install(system_peak_kib: u64) -> Result<()> {
    let receipt = Receipt::new(system_peak_kib).ok_or_else(|| ExportError::Unsupported("invalid system allocator peak in KiB".into()))?;
    GUARD.set(Guard(Mutex::new(receipt))).map_err(|_| ExportError::Unsupported("process peak guard already installed".into()))
}

pub fn receipt() -> Option<Receipt> {
    GUARD.get().map(|guard| *guard.0.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Sticky on both lost telemetry and excess. The CLI also calls this while
/// waiting for long batches, and again after joining the queue worker.
pub fn enforce() -> Result<()> {
    if let Some(guard) = GUARD.get() {
        let mut receipt = guard.0.lock().unwrap_or_else(PoisonError::into_inner);
        receipt.record(read_peak())?;
    }
    Ok(())
}

pub fn read_peak() -> Option<u64> {
    parse_peak(&std::fs::read_to_string("/proc/self/status").ok()?)
}

fn parse_peak(status: &str) -> Option<u64> {
    let mut fields = status.lines().find_map(|line| line.strip_prefix("VmHWM:"))?.split_ascii_whitespace();
    let peak = fields.next()?.parse::<u64>().ok()?;
    (peak > 0 && fields.next()? == "kB" && fields.next().is_none()).then_some(peak)
}

#[cfg(test)]
mod tests {
    use super::{Receipt, parse_peak};

    #[test]
    fn a_receding_or_missing_peak_cannot_turn_a_refusal_into_a_pass() {
        let mut guard = Receipt::new(1003).unwrap();
        assert!(guard.record(Some(1203)).is_ok());
        assert!(guard.record(Some(1204)).is_err());
        assert!(guard.record(Some(900)).is_err());
        assert_eq!(guard.peak_kib, Some(1204));
        let mut guard = Receipt::new(1003).unwrap();
        assert!(guard.record(None).is_err());
        assert!(guard.record(Some(900)).is_err());
        assert!(Receipt::new(0).is_none());
        assert!(Receipt::new(u64::MAX).is_none());
    }

    #[test]
    fn current_rss_and_unknown_units_are_never_used_as_a_peak() {
        assert_eq!(parse_peak("VmRSS:\t12 kB\nVmHWM:\t  89 kB\n"), Some(89));
        for status in ["VmRSS: 1 kB", "VmHWM: 0 kB", "VmHWM: 89", "VmHWM: 89 MB", "VmHWM: 89 kB extra"] {
            assert!(parse_peak(status).is_none());
        }
    }
}
