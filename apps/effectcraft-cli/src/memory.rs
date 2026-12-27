//! One process per measured export. The ordinary CLI only samples on request.

use std::io::Write;

#[cfg(target_os = "linux")]
use effectcraft_host::{credits, peak, peak::Checkpoint};
use serde_json::Value;
#[cfg(target_os = "linux")]
use serde_json::json;

use super::{Args, Failure, Session, usage_err};

// Only the optional Linux executable can install the guard. The normal
// CLI still supports --peak-rss without compiling a guard into its poll.
#[cfg(all(target_os = "linux", feature = "mimalloc-export"))]
pub(super) fn guarded() -> bool {
    peak::installed()
}

#[cfg(not(all(target_os = "linux", feature = "mimalloc-export")))]
pub(super) const fn guarded() -> bool {
    false
}

#[inline]
pub(super) fn enforce() -> Result<(), String> {
    #[cfg(all(target_os = "linux", feature = "mimalloc-export"))]
    peak::enforce().map_err(|e| e.to_string())?;
    Ok(())
}

// A measured baseline runs in a fresh process. Never replace a lost drain
// sample with a successful read from the error-reporting path.
#[cfg(target_os = "linux")]
static BASELINE_LOSS: std::sync::OnceLock<Checkpoint> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
fn baseline_peak(loss: &std::sync::OnceLock<Checkpoint>, at: Checkpoint, read: impl FnOnce() -> Option<u64>) -> Result<u64, Checkpoint> {
    if let Some(first) = loss.get() {
        return Err(*first);
    }
    read().ok_or_else(|| *loss.get_or_init(|| at))
}

#[cfg(target_os = "linux")]
fn checkpoint_name(at: Checkpoint) -> &'static str {
    match at {
        Checkpoint::Startup => "startup",
        Checkpoint::Admission => "admission",
        Checkpoint::Render => "render",
        Checkpoint::Monitor => "monitor",
        Checkpoint::MonitorExit => "monitor_exit",
        Checkpoint::Drain => "drain",
        Checkpoint::ErrorReport => "error_report",
    }
}

pub(super) fn validate(cmd: &str, args: &Args) -> Result<(), Failure> {
    if !guarded() && !args.flag("--peak-rss") {
        return Ok(());
    }
    if !cfg!(target_os = "linux") || cmd != "render" || args.flag("--queue") || args.flag("--allow-missing") || args.flag("--allow-missing-effects") {
        return usage_err("peak RSS requires a strict one-shot Linux render with --out");
    }
    // Reject this before setup can load a project and its saved queue,
    // start a provider or allocate a disk cache for an impossible delivery.
    if args.opt("--out").is_none_or(str::is_empty) {
        return usage_err("peak RSS requires a nonempty --out FILE");
    }
    // One queue item can publish several proxies before the delivery. VmHWM
    // cannot separate their peaks from that of the requested output.
    if args.flag("--deadline-ms") || args.flag("--proxy-out") {
        return usage_err("peak RSS requires a single output without deadline proxies");
    }
    #[cfg(target_os = "linux")]
    if guarded() {
        peak::enforce_at(Checkpoint::Startup).map_err(|e| Failure::Error(e.to_string()))?;
    } else if baseline_peak(&BASELINE_LOSS, Checkpoint::Startup, peak::read_peak).is_err() {
        return Err(Failure::Error("process peak RSS unavailable".into()));
    }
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
        #[cfg(target_os = "linux")]
        if guarded() {
            peak::enforce_at(Checkpoint::Admission).map_err(|e| Failure::Error(e.to_string()))?;
        }
    }
    Ok(())
}

/// A progress write can block the polling thread indefinitely. Keep the
/// worker's stop signal reachable even inside a long encode or trailer flush.
/// Start the monitor before dispatch so a spawn failure cannot orphan a job.
pub(super) fn supervise<T>(
    session: &mut Session,
    submit: impl FnOnce(&mut Session) -> Result<(), Failure>,
    drain: impl FnOnce(&mut Session) -> T,
) -> Result<T, Failure> {
    #[cfg(target_os = "linux")]
    if guarded() {
        return std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let monitor = std::thread::Builder::new()
                .name("export-rss".into())
                .spawn_scoped(scope, move || watch(receive, || peak::enforce_at(Checkpoint::Monitor).is_err()))
                .map_err(|e| Failure::Error(format!("cannot start peak RSS monitor: {e}")))?;
            submit(session)?;
            if let Some(job) = &session.render_job
                && send.send(job.shared.clone()).is_err()
            {
                job.cancel();
            }
            let result = drain(session);
            // Disconnect wakes the monitor immediately, including on unwind.
            drop(send);
            if monitor.join().is_err() {
                peak::monitor_lost();
            }
            Ok(result)
        });
    }
    submit(session)?;
    Ok(drain(session))
}

#[cfg(target_os = "linux")]
fn watch(
    queue: std::sync::mpsc::Receiver<std::sync::Arc<effectcraft_engine::render_queue::JobShared>>,
    refused: impl Fn() -> bool + std::panic::RefUnwindSafe,
) {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    let Ok(job) = queue.recv() else { return };
    // A blocked progress sink can also delay the final poll after the
    // worker exits. Release its queue state without waiting for that poll.
    let active = || !job.cancel.load(Ordering::Acquire) && !job.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).finished;
    while active() {
        // No queue lock across /proc. If sampling unwinds, close the guard
        // here, since a blocked progress writer can delay the join.
        let stop = std::panic::catch_unwind(&refused).unwrap_or_else(|_| {
            peak::monitor_lost();
            true
        });
        if stop {
            // Completion or an independent cancellation can race the read.
            // The latched refusal still reaches the final drain/error sample.
            if active() {
                job.cancel();
            }
            return;
        }
        if !matches!(queue.recv_timeout(Duration::from_millis(25)), Err(RecvTimeoutError::Timeout)) {
            return;
        }
    }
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
fn report(args: &Args, failed: bool) -> Option<Value> {
    if guarded() {
        return peak::receipt().map(guarded_report);
    }
    args.flag("--peak-rss").then(|| {
        let at = if failed { Checkpoint::ErrorReport } else { Checkpoint::Drain };
        let peak = baseline_peak(&BASELINE_LOSS, at, peak::read_peak);
        let status = match peak {
            Err(_) => "unavailable",
            Ok(_) if failed => "failed_export",
            Ok(_) => "baseline",
        };
        json!({
            "allocator": "system", "metric": "linux_process_vm_hwm", "peak_kib": peak.ok(),
            "telemetry_lost": peak.is_err(), "first_loss_at": peak.err().map(checkpoint_name),
            "credits": credit_report(), "status": status,
        })
    })
}

#[cfg(target_os = "linux")]
fn guarded_report(r: peak::Receipt) -> Value {
    let status = if r.first_excess_kib.is_some() {
        "exceeded"
    } else if r.unavailable || r.peak_kib.is_none() {
        "unavailable"
    } else {
        "within_limit"
    };
    let pressure = r.pressure;
    let contraction = pressure.first_contraction.map(|event| {
        json!({"request": event.request, "budget_bytes": event.budget_bytes, "peak_kib": event.peak_kib})
    });
    json!({
        "allocator": "mimalloc", "metric": "linux_process_vm_hwm", "status": status,
        "first_excess_kib": r.first_excess_kib, "telemetry_lost": r.unavailable,
        "first_loss_at": r.first_loss.map(|loss| checkpoint_name(loss.at)),
        "peak_before_loss_kib": r.first_loss.and_then(|loss| loss.prior_peak_kib),
        "batch_budget_bytes": r.batch_budget_bytes, "credits": credit_report(),
        "pressure": {
            "budget_requests": pressure.requests, "rss_limited_requests": pressure.rss_limited,
            "last_request_bytes": pressure.last_request_bytes, "last_request_peak_kib": pressure.last_request_peak_kib,
            "first_below_batch_budget": contraction, "rss_ceiling_bytes": r.headroom(),
        },
        "peak_kib": r.peak_kib, "system_peak_kib": r.system_peak_kib, "limit_kib": r.limit_kib,
    })
}

#[cfg(not(target_os = "linux"))]
fn report(_: &Args, _: bool) -> Option<Value> {
    None
}

// Snapshot both variants at the same point, after drain and cache flush
// but before the final progress line. Keep guard failures in error JSON.
pub(super) fn finish(response: &mut Value, args: &Args) -> Result<(), Failure> {
    #[cfg(target_os = "linux")]
    if guarded() {
        peak::enforce_at(Checkpoint::Drain).map_err(|e| Failure::Error(format!("{e} at queue drain. Output may already be published")))?;
    }
    if let Some(memory) = report(args, false) {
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
    #[cfg(target_os = "linux")]
    let sampled = if guarded() { peak::enforce_at(Checkpoint::ErrorReport).map_err(|e| e.to_string()) } else { Ok(()) };
    #[cfg(not(target_os = "linux"))]
    let sampled = enforce();
    if let Err(reason) = sampled
        && !message.contains(&reason)
    {
        message.push_str(". ");
        message.push_str(&reason);
    }
    if let Some(memory) = report(args, true) {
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::{Arc, atomic::Ordering, mpsc};

    use effectcraft_engine::render_queue::JobShared;

    #[test]
    fn peak_preflight_requires_a_destination_before_loading_a_saved_queue() {
        for extra in [vec![], vec!["--out="], vec!["--queue", "--out", "unused.mp4"]] {
            let mut flags = vec!["--project", "absent.ecproj", "--peak-rss"];
            flags.extend(extra);
            let args = super::Args::parse(flags.into_iter().map(String::from).collect()).unwrap();
            assert!(matches!(super::validate("render", &args), Err(super::Failure::Usage(_))));
        }
        // The ordinary CLI can still execute an entire saved queue.
        let args = super::Args::parse(vec!["--queue".into(), "saved.ecproj".into()]).unwrap();
        assert!(super::validate("render", &args).is_ok());
    }

    #[test]
    fn ordinary_jobs_leave_the_response_and_diagnostic_alone() {
        let args = super::Args::parse(vec!["render".into(), "--json".into()]).unwrap();
        let mut response = serde_json::json!({"rendered": []});
        let original = response.clone();
        assert!(super::finish(&mut response, &args).is_ok());
        let mut error = String::from("write failed");
        super::on_error(&mut response, &args, &mut error);
        assert_eq!(response, original);
        assert_eq!(error, "write failed");
    }

    #[test]
    fn failed_baseline_read_cannot_be_replaced_by_an_error_report_sample() {
        use super::{Checkpoint, baseline_peak};

        let loss = std::sync::OnceLock::new();
        assert!(baseline_peak(&loss, Checkpoint::Startup, || Some(800)).is_ok());
        assert_eq!(baseline_peak(&loss, Checkpoint::Drain, || None), Err(Checkpoint::Drain));
        assert_eq!(baseline_peak(&loss, Checkpoint::ErrorReport, || Some(1500)), Err(Checkpoint::Drain));
    }

    #[test]
    fn refusal_signals_the_worker_without_a_progress_poll() {
        let shared = Arc::new(JobShared::default());
        let (send, receive) = mpsc::channel();
        send.send(shared.clone()).unwrap();
        drop(send);
        super::watch(receive, || true);
        assert!(shared.cancel.load(Ordering::Acquire));
    }

    #[test]
    fn a_completed_worker_is_never_cancelled_by_a_late_monitor_start() {
        let shared = Arc::new(JobShared::default());
        shared.state.lock().unwrap().finished = true;
        let (send, receive) = mpsc::channel();
        send.send(shared.clone()).unwrap();
        drop(send);
        super::watch(receive, || true);
        assert!(!shared.cancel.load(Ordering::Acquire));
    }

    #[test]
    fn a_cancelled_job_needs_no_more_monitor_samples() {
        let shared = Arc::new(JobShared::default());
        shared.cancel();
        let (send, receive) = mpsc::channel();
        send.send(shared).unwrap();
        drop(send);
        let sampled = std::sync::atomic::AtomicBool::new(false);
        super::watch(receive, || sampled.swap(true, Ordering::Relaxed));
        assert!(!sampled.load(Ordering::Relaxed));
    }

    #[test]
    fn completion_during_a_refused_read_does_not_signal_a_finished_worker() {
        let shared = Arc::new(JobShared::default());
        let (send, receive) = mpsc::channel();
        send.send(shared.clone()).unwrap();
        drop(send);
        super::watch(receive, || {
            shared.state.try_lock().unwrap().finished = true;
            true
        });
        assert!(shared.state.lock().unwrap().finished);
        assert!(!shared.cancel.load(Ordering::Acquire));
    }

    #[test]
    fn an_unwinding_sample_stops_the_worker_before_the_cli_joins() {
        let shared = Arc::new(JobShared::default());
        shared.state.lock().unwrap().pause_requested = true;
        let (send, receive) = mpsc::channel();
        send.send(shared.clone()).unwrap();
        drop(send);
        super::watch(receive, || panic!("interrupted monitor"));
        assert!(shared.cancel.load(Ordering::Acquire));
        assert!(!shared.state.lock().unwrap().pause_requested);
    }

    #[test]
    fn drain_disconnect_releases_the_job_without_cancelling_it() {
        let shared = Arc::new(JobShared::default());
        let (send, receive) = mpsc::channel();
        send.send(shared.clone()).unwrap();
        drop(send);
        super::watch(receive, || false);
        assert!(!shared.cancel.load(Ordering::Acquire));
        assert!(Arc::try_unwrap(shared).is_ok());
    }
}
