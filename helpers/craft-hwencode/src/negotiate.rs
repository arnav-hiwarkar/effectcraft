//! Deterministic selection from supplied capabilities. A choice is a plan
//! to try, not evidence of a successful hardware session.
use serde::{Deserialize, Serialize};

use crate::{ActualSettings, AdapterKey, Backend, DeviceCaps, Plan, Refusal, map_rate};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Off,
    Auto,
    Required,
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub caps: DeviceCaps,
    pub same_adapter_as_render: bool,
    pub discrete: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub policy: Policy,
    pub chosen: Option<Chosen>,
    pub rejected: Vec<Rejected>,
    pub fallback_reason: Option<Refusal>,
}

impl Receipt {
    pub fn must_refuse_job(&self) -> bool {
        self.policy == Policy::Required && self.chosen.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chosen {
    pub backend: Backend,
    pub adapter: AdapterKey,
    pub actual: ActualSettings,
    pub predicted: Predicted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Predicted {
    /// None means unmeasured.
    pub sustained_fps: Option<f64>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rejected {
    pub backend: Backend,
    pub adapter: AdapterKey,
    pub reason: Refusal,
}

/// Off attempts no candidates, so its rejection list is empty. Required
/// never authorizes a software fallback, even if there are no candidates.
pub fn negotiate(policy: Policy, plan: &Plan, candidates: &[Candidate]) -> Receipt {
    let mut receipt = Receipt { policy, chosen: None, rejected: vec![], fallback_reason: None };
    if policy == Policy::Off {
        receipt.fallback_reason = Some(Refusal::Disabled);
        return receipt;
    }
    let mut ordered: Vec<_> = candidates.iter().collect();
    ordered.sort_by_key(|c| {
        let preference = match c.caps.backend {
            Backend::Vt => 0,
            Backend::Nvenc => 1,
            Backend::Qsv => 2,
            Backend::Amf => 3,
            Backend::Vaapi => 4,
            Backend::Mock => 5,
        };
        (!c.same_adapter_as_render, !c.discrete, preference)
    });
    for candidate in ordered {
        let caps = &candidate.caps;
        let backend = caps.backend;
        let adapter = caps.adapter.clone();
        // The plan names the preferred (render) adapter; each candidate is
        // screened as itself, so a second GPU is a real alternative rather
        // than an AdapterMismatch. The chosen adapter is in the receipt.
        let candidate_plan = Plan { adapter: adapter.clone(), ..plan.clone() };
        match caps.check(&candidate_plan).and_then(|()| map_rate(backend, &candidate_plan)) {
            Ok(actual) => {
                receipt.chosen =
                    Some(Chosen { backend, adapter, actual, predicted: Predicted { sustained_fps: None, note: "Sustained throughput is unmeasured.".into() } });
                return receipt;
            }
            Err(reason) => receipt.rejected.push(Rejected { backend, adapter, reason }),
        }
    }
    if policy == Policy::Auto {
        receipt.fallback_reason = Some(receipt.rejected.first().map_or(Refusal::NoDevice, |r| r.reason));
    }
    receipt
}

/// Notes may add diagnostics. All operational fields must match, including
/// the disclosure that a rate-control mode is approximate.
pub fn verify_actual(plan: &Plan, echoed: &ActualSettings, backend: Backend) -> Result<(), Refusal> {
    let expected = map_rate(backend, plan)?;
    // VA-API constant quality resolves against driver config attributes:
    // the echo must state ICQ (exact) or CQP (approximate), never the
    // unresolved candidate label, and the disclosure must match.
    if backend == Backend::Vaapi && expected.mode_label.starts_with("ICQ-or-CQP") {
        let resolved = match (echoed.mode_label.as_str(), echoed.approximate) {
            ("ICQ", false) | ("CQP", true) => true,
            _ => false,
        };
        if echoed.backend != backend || !resolved || echoed.settings != expected.settings {
            return Err(Refusal::SettingsMismatch);
        }
        return Ok(());
    }
    if echoed.backend != backend
        || echoed.mode_label != expected.mode_label
        || echoed.approximate != expected.approximate
        || echoed.settings != expected.settings
    {
        return Err(Refusal::SettingsMismatch);
    }
    Ok(())
}
