//! Child-probe evidence and packet framing. The caller supplies a monotonic
//! clock in seconds, so expiry and crash suppression need no wall clock.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{ActualSettings, AdapterKey, Backend, Plan, Refusal, verify_actual};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProbeKey {
    pub backend: Backend,
    pub adapter: AdapterKey,
    pub driver: String,
    pub helper_version: String,
    pub plan_fingerprint: String,
}

/// Scoped to a helper version. Plan's derived Debug includes the full rate
/// intent, colour and optional metadata, so different caps or HDR values
/// cannot share a positive result.
pub fn fingerprint(plan: &Plan) -> String {
    format!("{plan:?}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeOutcome {
    Verified { actual: ActualSettings },
    Refused(Refusal),
}

#[derive(Clone, Debug)]
pub struct CacheEntry {
    pub verified_at: u64,
    pub ttl_secs: u64,
    pub outcome: ProbeOutcome,
}

#[derive(Default, Debug)]
pub struct ProbeCache {
    entries: HashMap<ProbeKey, CacheEntry>,
}

impl ProbeCache {
    pub fn get(&self, key: &ProbeKey, now: u64) -> Option<&ProbeOutcome> {
        let entry = self.entries.get(key)?;
        (now.checked_sub(entry.verified_at)? < entry.ttl_secs).then_some(&entry.outcome)
    }

    pub fn insert(&mut self, key: ProbeKey, entry: CacheEntry) {
        self.entries.insert(key, entry);
    }
}

#[derive(Default, Debug)]
struct BlacklistEntry {
    strikes: u32,
    until: u64,
}

/// A driver crash suppresses all plans on that adapter. A driver change
/// gets a fresh attempt even before the old backoff expires.
#[derive(Default, Debug)]
pub struct Blacklist {
    entries: HashMap<(Backend, AdapterKey, String), BlacklistEntry>,
}

impl Blacklist {
    pub fn record_crash(&mut self, backend: Backend, adapter: &AdapterKey, driver: &str, now: u64) -> u32 {
        let entry = self.entries.entry((backend, adapter.clone(), driver.to_owned())).or_default();
        entry.strikes = entry.strikes.saturating_add(1);
        // Six doublings already exceed an hour. Bound the shift first.
        let delay = (60_u64 << entry.strikes.min(6)).min(3600);
        entry.until = now.saturating_add(delay);
        entry.strikes
    }

    pub fn is_blacklisted(&self, backend: Backend, adapter: &AdapterKey, driver: &str, now: u64) -> bool {
        self.entries.get(&(backend, adapter.clone(), driver.to_owned())).is_some_and(|e| now < e.until)
    }

    pub fn record_success(&mut self, backend: Backend, adapter: &AdapterKey, driver: &str) {
        self.entries.remove(&(backend, adapter.clone(), driver.to_owned()));
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeReport {
    pub machine: String,
    pub os: String,
    pub gpu: String,
    pub driver: String,
    pub backend: Backend,
    pub helper_version: String,
    pub requested: Plan,
    pub actual: Option<ActualSettings>,
    pub transport: String,
    pub bytes_per_frame_cpu: u64,
    pub sustained_fps: Option<f64>,
    pub size_bytes: Option<u64>,
    pub psnr_db: Option<f64>,
    pub refusal: Option<Refusal>,
    pub probe_frames_encoded: u32,
    pub packets_valid: bool,
}

impl ProbeReport {
    /// A refusal cannot also attest to an applied configuration. Partial
    /// output from a failed probe must never be cached as verified.
    pub fn validate(&self) -> Result<(), Refusal> {
        if [&self.machine, &self.os, &self.gpu, &self.driver, &self.helper_version, &self.transport].iter().any(|s| s.trim().is_empty()) {
            return Err(Refusal::InvalidMessage);
        }
        match (&self.actual, self.refusal) {
            (Some(_), Some(_)) => Err(Refusal::SettingsMismatch),
            (None, Some(_)) => Ok(()),
            (Some(_), None) if self.probe_frames_encoded == 0 || !self.packets_valid => Err(Refusal::ProbeFrameFailed),
            (Some(actual), None) if actual.backend != self.backend => Err(Refusal::SettingsMismatch),
            (Some(_), None) => Ok(()),
            (None, None) => Err(Refusal::ProbeFrameFailed),
        }
    }
}

/// Pass exit_ok for a normal protocol exit (including a reported refusal).
/// A killed child cannot vouch for a report it wrote before the crash.
pub fn outcome_from_child(exit_ok: bool, timed_out: bool, report: Option<ProbeReport>) -> ProbeOutcome {
    use ProbeOutcome::*;
    if timed_out {
        return Refused(Refusal::Timeout);
    }
    if !exit_ok {
        return Refused(Refusal::ProbeCrashed);
    }
    let Some(report) = report else {
        return Refused(Refusal::ProbeFrameFailed);
    };
    if let Err(reason) = report.validate() {
        return Refused(match reason {
            Refusal::InvalidMessage => Refusal::ProbeFrameFailed,
            other => other,
        });
    }
    match (report.actual, report.refusal) {
        (Some(actual), None) => match verify_actual(&report.requested, &actual, report.backend) {
            Ok(()) => Verified { actual },
            Err(reason) => Refused(reason),
        },
        (_, Some(reason)) => Refused(reason),
        _ => Refused(Refusal::ProbeFrameFailed),
    }
}

/// Count nonempty NAL units, consuming the packet exactly.
pub fn validate_length_prefixed(mut data: &[u8]) -> Result<usize, Refusal> {
    let mut count = 0usize;
    while !data.is_empty() {
        let (header, body) = data.split_first_chunk::<4>().ok_or(Refusal::InvalidPacket)?;
        let size = usize::try_from(u32::from_be_bytes(*header)).map_err(|_| Refusal::InvalidPacket)?;
        if size == 0 {
            return Err(Refusal::InvalidPacket);
        }
        data = body.get(size..).ok_or(Refusal::InvalidPacket)?;
        count = count.checked_add(1).ok_or(Refusal::InvalidPacket)?;
    }
    if count == 0 { Err(Refusal::InvalidPacket) } else { Ok(count) }
}

/// Convert Annex B start codes to four-byte lengths. The optional fourth
/// byte and trailing zero bytes belong to the delimiter, not the NAL.
pub fn annex_b_to_length_prefixed(data: &[u8]) -> Result<Vec<u8>, Refusal> {
    let start = &[0, 0, 1];
    let mut rest = data.strip_prefix(&[0, 0, 0, 1]).or_else(|| data.strip_prefix(start)).ok_or(Refusal::InvalidPacket)?;
    let mut out = Vec::new();
    loop {
        let end = rest.windows(3).position(|w| w == start).unwrap_or(rest.len());
        let (mut nal, tail) = rest.split_at(end);
        while let Some(body) = nal.strip_suffix(&[0]) {
            nal = body;
        }
        if nal.is_empty() {
            return Err(Refusal::InvalidPacket);
        }
        let len = u32::try_from(nal.len()).map_err(|_| Refusal::InvalidPacket)?;
        out.try_reserve(nal.len().checked_add(4).ok_or(Refusal::InvalidPacket)?).map_err(|_| Refusal::InvalidPacket)?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
        if tail.is_empty() {
            return Ok(out);
        }
        rest = tail.strip_prefix(start).ok_or(Refusal::InvalidPacket)?;
    }
}
