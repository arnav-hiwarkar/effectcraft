//! Export a composition through a video helper program, for people who write or test one
//! (`docs/video-helper-protocol.md`). The software control bypasses automatic hardware selection.
//!
//! `hardware_export HELPER PROJECT COMP OUTPUT h264|hevc [KBPS [--vt-quality-permille=Q]]`; with `-` for HELPER the built-in
//! encoder runs, to compare. It prints which encoder ran and, when it was not the helper, why.
//! See docs/tessera/hardware.md for the separate --pair throughput experiment.

#[cfg(not(target_arch = "wasm32"))]
#[path = "hardware_export/pair.rs"]
mod pair;

#[cfg(not(target_arch = "wasm32"))]
use std::process::{Command, ExitCode};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use effectcraft_engine::project::render_queue::RenderStatus;
#[cfg(not(target_arch = "wasm32"))]
use effectcraft_host::hardware::{HardwareExporter, VideoHelperEncoder};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hardware_export: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, rest @ ..] = &args[..]
        && mode == "--pair"
    {
        return pair::run(rest);
    }
    if let [mode, rest @ ..] = &args[..]
        && mode == "--fleet"
    {
        return pair::fleet::run(rest);
    }
    let probe = args.first().is_some_and(|arg| arg == "--probe");
    let control = args.first().is_some_and(|arg| arg == "--control");
    let automatic = args.first().is_some_and(|arg| arg == "--auto");
    let args = if probe || control || automatic { &args[1..] } else { &args[..] };
    let usage = "usage: hardware_export HELPER|- PROJECT COMP OUTPUT h264|hevc [KBPS [--vt-quality-permille=1..1000]]";
    let [helper, project, comp, output, format, rest @ ..] = args else { return Err(usage.into()) };
    if !matches!(format.as_str(), "h264" | "hevc") {
        return Err(usage.into());
    }
    if (control || automatic) && (helper != "-" || rest.len() != 1) {
        return Err("expected --control or --auto followed by - PROJECT COMP OUTPUT h264|hevc KBPS".into());
    }
    let quality = match rest {
        [] | [_] => None,
        [_, flag] if helper != "-" => {
            let q = flag.strip_prefix("--vt-quality-permille=").and_then(|v| v.parse::<u16>().ok()).filter(|q| (1..=1000).contains(q));
            Some(q.ok_or(usage)?)
        }
        _ => return Err(usage.into()),
    };
    let mut s = effectcraft_host::headless_session();
    if helper == "-" && !probe && !automatic {
        s.exporter = Some(Arc::new(effectcraft_host::FileExporter::default()));
    } else if probe {
        if quality.is_some() || rest.len() != 1 {
            return Err("the pair trial requires explicit bitrate control".into());
        }
        let encoder = VideoHelperEncoder::from_adapters(vec![pair::adapter(helper)?])?;
        s.exporter = Some(Arc::new(HardwareExporter::new(encoder)));
    } else if !automatic {
        let program = std::path::absolute(helper).map_err(|e| e.to_string())?;
        let mut encoder = VideoHelperEncoder::new(move || {
            let mut c = Command::new(&program);
            c.arg("--effectcraft-helper");
            c
        });
        encoder.vt_quality_permille = quality;
        s.exporter = Some(Arc::new(HardwareExporter::new(encoder)));
    }
    s.execute("file.open", json!({"path": project})).map_err(|e| e.to_string())?;
    for k in 0..s.project.render_queue.len() {
        s.execute("renderQueue.setRender", json!({"index": k + 1, "render": false})).map_err(|e| e.to_string())?;
    }
    let mut item = json!({"comp": comp, "output": output, "format": format, "timeSpan": "comp", "rateControl": "bitrate"});
    if let [kbps, ..] = rest {
        item["bitrate"] = json!(kbps.parse::<u32>().map_err(|e| e.to_string())?);
    }
    s.execute("renderQueue.add", item).map_err(|e| e.to_string())?;
    let id = s.project.render_queue.last().map(|i| i.id);
    let before = effectcraft_media::gop_stats();
    let start = std::time::Instant::now();
    s.execute("renderQueue.render", json!({"wait": true})).map_err(|e| e.to_string())?;
    let item = s.project.render_queue.iter().find(|i| Some(i.id) == id).ok_or("the item is gone")?;
    match &item.status {
        RenderStatus::Done if probe || control || automatic => {
            let elapsed = start.elapsed().as_secs_f64();
            let after = effectcraft_media::gop_stats();
            let timing = item.last_timing.as_ref().ok_or("missing export receipt")?;
            let route = if automatic {
                pair::Route::Auto
            } else if control {
                pair::Route::Software
            } else {
                pair::Route::Probe
            };
            pair::report(timing, elapsed, before, after, route)
        }
        RenderStatus::Done => {
            let timing = item.last_timing.as_ref().map(|t| format!("{}\n{}", t.encoder, t.summary())).unwrap_or_default();
            println!("{output}: {:.2} s\n{timing}", item.render_time.unwrap_or(0.0));
            Ok(())
        }
        RenderStatus::Failed(e) => Err(e.clone()),
        other => Err(other.label().to_string()),
    }
}

#[cfg(target_arch = "wasm32")]
fn main() -> Result<(), String> {
    Err("a video helper requires a native host".into())
}
