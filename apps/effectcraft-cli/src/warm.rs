//! Development-only, sequential export batch. All inputs (including trusted
//! video adapter paths) are fixed at exec. The pipe can only release the next
//! job in that exact batch, never supply arguments or dispatch a CLI command.

mod pipe;

use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Args, Failure, Session, emit, output_frames, render_job};
use pipe::{Inbox, invalid, send};

const CHILD: &str = "--private-export-worker";
const MAX_JOBS: usize = 32;
const MAX_FRAMES: u64 = 4096;
const IDLE: Duration = Duration::from_secs(15);
const RENDER: Duration = Duration::from_secs(30 * 60);

pub(super) fn dispatch(raw: &[String]) -> Option<Result<(), Failure>> {
    let [cmd, mode, tail @ ..] = raw else { return None };
    if cmd != "render" {
        return None;
    }
    match mode.as_str() {
        "--warm-batch" => Some(batch(tail)),
        CHILD => Some(worker(tail).map_err(|e| Failure::Error(format!("private worker: {e}")))),
        _ => None,
    }
}

// Positive list independent of the global CLI parser. In particular no queue,
// missing-input exceptions, bridge, scripts, automation roots or saves.
fn job(raw: &[String]) -> Result<Args, String> {
    let args = Args::parse(raw.to_vec())?;
    let mut seen = std::collections::HashSet::new();
    for (key, _) in &args.opts {
        match key.as_str() {
            "--video-helper" => continue,
            "--project"
            | "--demo"
            | "--comp"
            | "--out"
            | "--format"
            | "--start"
            | "--end"
            | "--work-area"
            | "--fps"
            | "--resolution"
            | "--quality"
            | "--channels"
            | "--jpeg-quality"
            | "--bitrate"
            | "--prores"
            | "--audio"
            | "--profile"
            | "--level"
            | "--rate-control"
            | "--video-quality"
            | "--keyint"
            | "--webm-codec"
            | "--audio-bitrate"
            | "--opus-app"
            | "--exr-compression"
            | "--exr-depth"
            | "--gpu"
            | "--progress"
            | "--video-encoder"
            | "--vt-quality-permille" => {}
            _ => return Err(format!("{key} is unavailable in a strict export batch")),
        }
        if !seen.insert(key) {
            return Err(format!("duplicate {key} in export job"));
        }
    }
    if !args.pos.is_empty()
        || args.project.is_some() == args.flag("--demo")
        || args.project.as_deref() == Some("")
        || args.opt("--out").is_none_or(str::is_empty)
    {
        return Err("each export needs one project or --demo, and --out FILE".into());
    }
    if args.flag("--work-area") && (args.flag("--start") || args.flag("--end")) {
        return Err("--work-area conflicts with --start and --end".into());
    }
    // Non-finite JSON numbers become null and could silently select defaults.
    for key in ["--start", "--end", "--fps", "--jpeg-quality", "--bitrate", "--video-quality", "--keyint", "--audio-bitrate"] {
        if args.num(key)?.is_some_and(|n| !n.is_finite()) {
            return Err(format!("{key} needs a finite number"));
        }
    }
    if args.opt("--resolution").is_some_and(|v| v.parse::<f64>().is_ok_and(|n| !n.is_finite())) {
        return Err("non-finite resolution".into());
    }
    Ok(args)
}

fn jobs(raw: &[String]) -> Result<Vec<Args>, String> {
    if std::env::var_os("EFFECTCRAFT_HELPERS").is_some_and(|v| v == "1") {
        return Err("external effect helpers require one-shot render".into());
    }
    if raw.iter().map(|a| a.len() + 1).sum::<usize>() > 64 * 1024 {
        return Err("export arguments exceed 64 KiB".into());
    }
    let mut jobs = Vec::new();
    for group in raw.split(|a| a == "--next") {
        if jobs.len() >= MAX_JOBS {
            return Err(format!("at most {MAX_JOBS} export jobs per batch"));
        }
        jobs.push(job(group).map_err(|e| format!("job {}: {e}", jobs.len() + 1))?);
    }
    Ok(jobs)
}

/// Check the actual queue after the new item is added. An old project item
/// that could not be unchecked must never run on the worker.
pub(super) fn admit(s: &Session, disconnected: &AtomicBool) -> Result<(), Failure> {
    let Some((item, previous)) = s.project.render_queue.split_last() else { return Err("missing export item".to_owned().into()) };
    if !item.is_queued() || previous.iter().any(|i| i.is_queued() || i.id == item.id) || item.output_modules().count() != 1 {
        return Err("expected only the requested export".to_owned().into());
    }
    if !matches!(output_frames(s, item), Some(1..=MAX_FRAMES)) {
        return Err(format!("batch exports require 1 to {MAX_FRAMES} frames per job").into());
    }
    if disconnected.load(Ordering::Acquire) {
        return Err("export parent disconnected".to_owned().into());
    }
    Ok(())
}

fn executable() -> io::Result<PathBuf> {
    if cfg!(target_os = "linux") { Ok(PathBuf::from("/proc/self/exe")) } else { std::env::current_exe() }
}

// Linux binds the running image even during an upgrade. Other Unix targets
// require a stable, trusted installation. The checksum only detects skew.
fn hello(raw: &[String], first: usize) -> io::Result<Value> {
    let image = std::fs::metadata(executable()?)?;
    let mut args = DefaultHasher::new();
    raw.hash(&mut args);
    let build = (image.dev(), image.ino(), image.len(), image.ctime(), image.ctime_nsec());
    Ok(json!(["effectcraft-export", 1, env!("CARGO_PKG_VERSION"), build, first, args.finish()]))
}

fn require_pipe(file: impl AsFd) -> io::Result<()> {
    if !File::from(file.as_fd().try_clone_to_owned()?).metadata()?.file_type().is_fifo() {
        return Err(invalid("expected inherited pipes"));
    }
    Ok(())
}

fn worker(tail: &[String]) -> io::Result<()> {
    require_pipe(io::stdin())?;
    require_pipe(io::stdout())?;
    let (start, raw) = tail.split_first().ok_or_else(|| invalid("missing job index"))?;
    let jobs = jobs(raw).map_err(invalid)?;
    let first = start.parse::<usize>().ok().filter(|i| *i < jobs.len()).ok_or_else(|| invalid("invalid job index"))?;
    let requests = Inbox::open(io::stdin())?;
    let mut out = io::stdout();
    let version = hello(raw, first)?;
    send(&mut out, &version)?;
    requests.require(&version, IDLE)?;
    for (index, args) in jobs.iter().enumerate().skip(first) {
        let id = index + 1;
        requests.require(&json!(["render", id]), IDLE)?;
        let receipt = match render_job(args, Some(&requests.disconnected)) {
            Ok(receipt) => receipt,
            Err(e) => {
                send(&mut out, &json!([id, "error", e.message()]))?;
                return Ok(());
            }
        };
        // Font scans populate an append-only, process-global database.
        let retire = effectcraft_engine::text::fonts::system_scanned();
        let status = if retire { "retire" } else { "done" };
        send(&mut out, &json!([id, status, receipt]))?;
        if retire {
            break;
        }
    }
    Ok(())
}

fn batch(raw: &[String]) -> Result<(), Failure> {
    let json_out = raw.first().is_some_and(|s| s == "--json");
    let raw = if json_out { &raw[1..] } else { raw };
    let count = jobs(raw).map_err(Failure::Usage)?.len();
    let mut receipts = Vec::new();
    let result = supervise(raw, count, &mut receipts);
    if json_out {
        let mut report = json!({"jobs": receipts});
        if let Err(e) = &result {
            report["error"] = json!(e.to_string());
        }
        emit(&report, true);
    }
    result.map_err(|e| Failure::Error(e.to_string()))
}

fn supervise(raw: &[String], count: usize, receipts: &mut Vec<Value>) -> io::Result<()> {
    while receipts.len() < count {
        let first = receipts.len();
        let version = hello(raw, first)?;
        let mut child = Command::new(executable()?)
            .args(["render", CHILD])
            .arg(first.to_string())
            .args(raw)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let result = exchange(&mut child, &version, count, receipts);
        // Closing our request pipe signals cancellation. Give the export
        // loop a bounded chance to drain and clean up before a hard stop.
        let exit = finish(&mut child);
        if exit.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Err(e) = result.and(exit) {
            // A job may already have published before its reply was lost.
            // Never replay it or reuse the worker after any protocol error.
            return Err(io::Error::other(format!("worker stopped after {} acknowledged jobs: {e}", receipts.len())));
        }
    }
    Ok(())
}

fn finish(child: &mut Child) -> io::Result<()> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() { Ok(()) } else { Err(io::Error::other(format!("worker exited with {status}"))) };
        }
        if start.elapsed() >= IDLE {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "worker did not exit"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn exchange(child: &mut Child, version: &Value, count: usize, receipts: &mut Vec<Value>) -> io::Result<()> {
    let mut requests = child.stdin.take().ok_or_else(|| invalid("worker has no input"))?;
    let replies = Inbox::open(child.stdout.take().ok_or_else(|| invalid("worker has no output"))?)?;
    replies.require(version, IDLE)?;
    send(&mut requests, version)?;
    for id in receipts.len() + 1..=count {
        send(&mut requests, &json!(["render", id]))?;
        let reply = replies.receive(RENDER)?;
        let (receipt, retire) = decode(&reply, id)?;
        receipts.push(json!({"job": id, "worker": child.id(), "result": receipt}));
        if retire {
            break;
        }
    }
    drop(requests);
    replies.end(IDLE)
}

fn decode(reply: &Value, id: usize) -> io::Result<(&Value, bool)> {
    let Some([job, status, result]) = reply.as_array().map(Vec::as_slice) else { return Err(invalid("invalid worker reply")) };
    if job.as_u64() != Some(id as u64) {
        return Err(invalid("unexpected export job identity"));
    }
    match status.as_str() {
        Some("error") => Err(io::Error::other(format!("job {id}: {}", result.as_str().unwrap_or("unknown worker error")))),
        Some("done" | "retire") if result["rendered"].as_array().is_some_and(|v| v.len() == 1 && v[0]["output"].is_string()) => {
            Ok((result, status == "retire"))
        }
        _ => Err(invalid("missing or invalid export receipt")),
    }
}

#[cfg(test)]
mod tests {
    use super::{AtomicBool, IDLE, Inbox, Session, admit, decode, hello, job, send};
    use serde_json::json;
    use std::io::{self, Cursor};

    #[test]
    fn batch_cannot_dispatch_or_relax_a_render() {
        let parse = |extra: &[&str]| {
            let mut argv = vec!["one.ecproj".to_owned(), "--out".to_owned(), "one.mp4".to_owned()];
            argv.extend(extra.iter().map(|s| s.to_string()));
            job(&argv)
        };
        assert!(parse(&["--comp", "Main", "--video-helper", "vt=/adapter", "--video-helper", "qsv=/fallback"]).is_ok());
        for extra in [
            &["exec", "file.open"][..],
            &["mcp"],
            &["--queue"],
            &["--allow-missing"],
            &["--allow-missing-effects"],
            &["--bridge", "9877"],
            &["--automation-write-root", "/"],
            &["--save-as", "other.ecproj"],
            &["--out", "other.mp4"],
            &["--fps", "NaN"],
            &["--demo"],
        ] {
            assert!(parse(extra).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn handshake_binds_the_full_batch_and_requests_cannot_supply_new_arguments() -> io::Result<()> {
        let mut data = Vec::new();
        send(&mut data, &hello(&["a.ecproj".into(), "--out=a.mp4".into()], 0)?)?;
        send(&mut data, &json!(["render", 1, "--allow-missing"]))?;
        let input = Inbox::open(Cursor::new(data))?;
        assert!(input.require(&hello(&["a.ecproj".into(), "--out=b.mp4".into()], 0)?, IDLE).is_err());
        assert!(input.require(&json!(["render", 1]), IDLE).is_err());
        Ok(())
    }

    #[test]
    fn stale_or_partial_success_cannot_advance_the_batch() {
        let receipt = json!([1, "retire", {"rendered": [{"output": "a.mp4"}]}]);
        assert!(matches!(decode(&receipt, 1), Ok((_, true))));
        assert!(decode(&receipt, 2).is_err());
        assert!(decode(&json!([2, "done", {"rendered": []}]), 2).is_err());
        assert!(decode(&json!([2, "error", "flush failed"]), 2).is_err());
    }

    #[test]
    fn admission_rejects_old_queue_items_disconnection_and_oversize_jobs() -> Result<(), String> {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name":"Main","frameRate":30,"duration":600})).map_err(|e| e.to_string())?;
        s.execute("renderQueue.add", json!({"output":"long.gif"})).map_err(|e| e.to_string())?;
        let connected = AtomicBool::new(false);
        assert!(admit(&s, &connected).is_err());
        s.execute("renderQueue.add", json!({"output":"short.gif","start":0,"end":1})).map_err(|e| e.to_string())?;
        assert!(admit(&s, &connected).is_err());
        s.execute("renderQueue.setRender", json!({"index":1,"render":false})).map_err(|e| e.to_string())?;
        assert!(admit(&s, &connected).is_ok());
        assert!(admit(&s, &AtomicBool::new(true)).is_err());
        Ok(())
    }
}
