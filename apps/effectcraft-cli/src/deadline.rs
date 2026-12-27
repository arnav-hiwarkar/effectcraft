//! Only a strict, one-shot native queue render can request a deadline.
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use effectcraft_host::deadline::DeadlineExporter;
use serde_json::Value;

use super::{Args, Failure, Session, from_cwd, usage_err};

const BUDGET: &str = "--deadline-ms";
const PROXY: &str = "--proxy-out";
const FIRST: &str = "--proxy-estimate-ms";
const DELIVERY: &str = "--delivery-estimate-ms";
const HALF: &str = "--proxy-half-rate";

fn duration(args: &Args, flag: &str) -> Result<Duration, Failure> {
    match args.opts(flag).as_slice() {
        // Without an explicit estimate, admit the first movie optimistically.
        // Later admissions still have to cover the measured forecast.
        [] if flag != BUDGET => Ok(Duration::from_nanos(1)),
        [value] => value
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Duration::from_millis)
            .ok_or_else(|| Failure::Usage(format!("{flag} needs a positive whole number of milliseconds"))),
        _ => usage_err(&format!("supply exactly one {flag}")),
    }
}

pub(super) fn validate(cmd: &str, args: &Args) -> Result<(), Failure> {
    if ![BUDGET, PROXY, FIRST, DELIVERY, HALF].iter().any(|k| args.flag(k)) {
        return Ok(());
    }
    if cmd != "render" || args.flag("--queue") || args.flag("--allow-missing") || args.flag("--allow-missing-effects") || args.flag("--video-helper") {
        return usage_err("deadline proxies require a strict one-shot render without a video helper");
    }
    if !(1..=4).contains(&args.opts(PROXY).len()) {
        return usage_err("supply one to four --proxy-out paths, smallest first");
    }
    for flag in [BUDGET, FIRST, DELIVERY] {
        duration(args, flag)?;
    }
    Ok(())
}

pub(super) fn install(args: &Args, session: &mut Session) -> Result<Option<Arc<DeadlineExporter>>, Failure> {
    if !args.flag(BUDGET) {
        return Ok(None);
    }
    let Some((item, previous)) = session.project.render_queue.split_last() else { return usage_err("missing deadline movie") };
    let format = item.output.format;
    if !format.is_movie()
        || !item.is_queued()
        || previous.iter().any(|i| i.is_queued() || i.id == item.id)
        || item.output_modules().count() != 1
        || session.prefs.export.segment_movies
        || std::env::var("EFFECTCRAFT_TESSERA_EVEN_GROUPS").is_ok_and(|v| v == "1")
    {
        return usage_err("deadline proxies require one continuous, unsegmented movie");
    }
    let mut paths = Vec::new();
    for path in args.opts(PROXY) {
        if !Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension())) {
            return usage_err(&format!("--proxy-out requires a .{} file for this movie", format.extension()));
        }
        paths.push(from_cwd(path)?);
    }
    let announce = |item: &Value| note!("published {item}");
    let exporter =
        Arc::new(DeadlineExporter::new(paths, duration(args, BUDGET)?, duration(args, FIRST)?, duration(args, DELIVERY)?, args.flag(HALF), announce));
    session.exporter = Some(exporter.clone());
    Ok(Some(exporter))
}

pub(super) fn attach(result: Result<Value, Failure>, exporter: Option<&DeadlineExporter>) -> Result<Value, Failure> {
    let Some(exporter) = exporter else { return result };
    let Some(receipt) = exporter.receipt() else {
        return result.and_then(|_| Err(Failure::Error("missing deadline receipt".into())));
    };
    match result {
        Ok(mut response) => {
            response["deadline"] = receipt.clone();
            Ok(response)
        }
        Err(error) => Err(Failure::Deadline(error.message(), receipt.clone())),
    }
}
