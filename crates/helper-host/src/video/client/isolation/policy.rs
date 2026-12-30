//! Host-only diagnostic switch for named adapters after hello, before encode.open.
//! EFFECTCRAFT_HW_PROBE_POLICY=audit emits receipts. Replace audit with a comma-separated
//! list of device:0123456789abcdef or plan:0123456789abcdef entries to refuse matches.
//! Keys are local cache generations. Recollect after helper, driver or toolchain changes.
//! Neither a key nor an admitted probe qualifies a session for Hardware or Auto.
use super::{VideoError, blocklist};
use std::ffi::OsStr;

pub(super) fn receipt(device: u64, plan: Option<u64>, decision: &str) {
    use std::io::Write;
    let row = serde_json::json!({
        "event": "hw_probe_policy_v1",
        "device": format!("device:{device:016x}"),
        "plan": plan.map(|id| format!("plan:{id:016x}")),
        "decision": decision,
        "helper_licence": "review_required",
        "physical_encode_proven": false,
    });
    let _ = writeln!(std::io::stderr().lock(), "{row}");
}

fn refusal(value: &OsStr, device: u64, plan: u64) -> Option<&'static str> {
    let Some(list) = value.to_str() else { return Some("invalid_policy") };
    if list == "audit" {
        return None;
    }
    for entry in list.split(',') {
        let Some((scope, id)) = entry.split_once(':') else { return Some("invalid_policy") };
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some("invalid_policy");
        }
        let key = match scope {
            "device" => device,
            "plan" => plan,
            _ => return Some("invalid_policy"),
        };
        if u64::from_str_radix(id, 16) == Ok(key) {
            return Some("denylisted");
        }
    }
    None
}

type Ticket = Result<Option<blocklist::ProbeTicket>, VideoError>;

pub(super) fn check(value: &OsStr, device: u64, plan: u64, ticket: impl FnOnce() -> Ticket) -> Ticket {
    if let Some(reason) = refusal(value, device, plan) {
        receipt(device, Some(plan), reason);
        return Err(VideoError::ProbeDenied);
    }
    let result = ticket();
    let decision = match &result {
        Ok(Some(_)) => "probe_admitted",
        Ok(None) => "probe_uncached",
        Err(VideoError::CachedUnsupported) => "cached_unsupported",
        Err(VideoError::CachedTimeout) => "cached_timeout",
        Err(_) => "refused",
    };
    receipt(device, Some(plan), decision);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_or_malformed_never_reserves_a_probe() {
        for value in ["device:0000000000000001", "device:0000000000000003,plan:0000000000000002", "", "plan:2", "bad:0000000000000003", "plan:000000000000000g"]
        {
            assert!(matches!(check(value.as_ref(), 1, 2, || panic!("unexpected ticket")), Err(VideoError::ProbeDenied)));
        }
    }

    #[test]
    fn unrelated_keys_and_audit_preserve_cache_decisions() {
        for value in ["audit", "device:0000000000000002,plan:0000000000000001"] {
            assert!(matches!(check(value.as_ref(), 1, 2, || Err(VideoError::CachedTimeout)), Err(VideoError::CachedTimeout)));
            assert!(matches!(check(value.as_ref(), 1, 2, || Ok(None)), Ok(None)));
        }
    }
}
