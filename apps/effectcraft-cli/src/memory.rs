//! One process per measured export. The ordinary CLI only samples on request.

use std::io::Write;

#[cfg(target_os = "linux")]
use effectcraft_host::{credits, peak};
use serde_json::Value;
#[cfg(target_os = "linux")]
use serde_json::json;

use super::{Args, Failure, Session, usage_err};

#[cfg(target_os = "linux")]
pub(super) fn guarded() -> bool {
    peak::receipt().is_some()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn guarded() -> bool {
    false
}

pub(super) fn enforce() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    peak::enforce().map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn validate(cmd: &str, args: &Args) -> Result<(), Failure> {
    if !guarded() && !args.flag("--peak-rss") {
        return Ok(());
    }
    if !cfg!(target_os = "linux") || cmd != "render" || args.flag("--queue") || args.flag("--allow-missing") || args.flag("--allow-missing-effects") {
        return usage_err("peak RSS requires a strict one-shot Linux render with --out");
    }
    // One queue item can publish several proxies before the delivery. VmHWM
    // cannot separate their peaks from that of the requested output.
    if args.flag("--deadline-ms") || args.flag("--proxy-out") {
        return usage_err("peak RSS requires a single output without deadline proxies");
    }
    #[cfg(target_os = "linux")]
    if !guarded() && peak::read_peak().is_none() {
        return Err(Failure::Error("process peak RSS unavailable".into()));
    }
    enforce()?;
    Ok(())
}

pub(super) fn admit(session: &Session, args: &Args) -> Result<(), Failure> {
    if guarded() || args.flag("--peak-rss") {
        let Some((item, previous)) = session.project.render_queue.split_last() else { return usage_err("missing export item") };
        if !item.is_queued() || previous.iter().any(|i| i.is_queued() || i.id == item.id) || item.output_modules().count() != 1 {
            return usage_err("peak guard requires a single queued output");
        }
        let prefs = &session.prefs.export;
        let segmented = if item.output.format.is_sequence() { prefs.segment_sequences } else { prefs.segment_movies };
        if segmented {
            return usage_err("peak guard requires unsegmented output");
        }
        enforce()?;
    }
    Ok(())
}

// Keep estimates separate from measured RSS. An explicit reservation
// (for example, the writer) can exist without automatic window metering.
#[cfg(target_os = "linux")]
fn credit_report() -> Value {
    use credits::Stage;

    let r = credits::receipt();
    json!({
        "automatic": credits::enabled(),
        "limit_bytes": r.limit, "peak_bytes": r.peak, "live_bytes": r.live,
        "grants": r.grants, "denied": r.denied, "busy": r.busy,
        "fallbacks": r.fallbacks, "unfunded": r.unfunded, "fallback_bytes": r.fallback_bytes,
        "stage_peak_bytes": {
            "decode": r.stage(Stage::Decode).peak,
            "composite": r.stage(Stage::Composite).peak,
            "convert": r.stage(Stage::Convert).peak,
            "encode": r.stage(Stage::Encode).peak,
            "mux": r.stage(Stage::Mux).peak,
            "write": r.stage(Stage::Write).peak,
            "retain": r.stage(Stage::Retain).peak,
        },
    })
}

#[cfg(target_os = "linux")]
fn report(args: &Args) -> Option<Value> {
    if let Some(r) = peak::receipt() {
        let status = if r.first_excess_kib.is_some() {
            "exceeded"
        } else if r.unavailable || r.peak_kib.is_none() {
            "unavailable"
        } else {
            "within_limit"
        };
        return Some(json!({
            "allocator": "mimalloc", "metric": "linux_process_vm_hwm", "status": status,
            "first_excess_kib": r.first_excess_kib, "telemetry_lost": r.unavailable,
            "batch_budget_bytes": r.batch_budget_bytes, "credits": credit_report(),
            "peak_kib": r.peak_kib, "system_peak_kib": r.system_peak_kib, "limit_kib": r.limit_kib,
        }));
    }
    args.flag("--peak-rss").then(|| {
        let peak = peak::read_peak();
        json!({
            "allocator": "system", "metric": "linux_process_vm_hwm", "peak_kib": peak,
            "credits": credit_report(),
            "status": if peak.is_some() { "baseline" } else { "unavailable" },
        })
    })
}

#[cfg(not(target_os = "linux"))]
fn report(_: &Args) -> Option<Value> {
    None
}

// Snapshot both variants at the same point, after drain and cache flush
// but before the final progress line. Keep guard failures in error JSON.
pub(super) fn finish(response: &mut Value, args: &Args) -> Result<(), Failure> {
    enforce().map_err(|e| Failure::Error(format!("{e} at queue drain. Output may already be published")))?;
    if let Some(memory) = report(args) {
        if memory["peak_kib"].is_null() {
            return Err(Failure::Error("process peak RSS unavailable at queue drain. Output may already be published".into()));
        }
        attach(response, args, memory);
    }
    Ok(())
}

pub(super) fn on_error(response: &mut Value, args: &Args, message: &mut String) {
    // A worker that sees the stop flag first can report only "User Stopped".
    // Retain the worker's own error and any cleanup details alongside the cause.
    if let Err(reason) = enforce()
        && !message.contains(&reason)
    {
        message.push_str(". ");
        message.push_str(&reason);
    }
    if let Some(mut memory) = report(args) {
        if !guarded() {
            memory["status"] = "failed_export".into();
        }
        attach(response, args, memory);
    }
}

fn attach(response: &mut Value, args: &Args, memory: Value) {
    if args.flag("--json") {
        response["memory"] = memory;
    } else {
        let _ = writeln!(std::io::stderr(), "memory: {memory}");
    }
}
