//! Operator-only crossover trial. Separate export processes keep decoder
//! counters independent. No changes to application admission or VT leases.
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use effectcraft_helper_host::video::client::{MIN_PAIR_SPEEDUP, pair_speedup};
use effectcraft_host::hardware::VideoAdapter;
use effectcraft_media::GopStats;
use effectcraft_project::render_queue::{EncoderChoice, RenderTiming};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "fleet.rs"]
pub(super) mod fleet;

pub(super) fn adapter(spec: &str) -> Result<VideoAdapter, String> {
    if !matches!(spec.split_once('='), Some(("nvenc-probe" | "qsv-probe" | "amf-probe" | "vaapi-probe" | "mf-probe" | "d3d12va-probe" | "vt-probe", _))) {
        return Err("expected a single hardware API-probe=ABSOLUTE_PATH".into());
    }
    spec.parse()
}

pub(super) enum Route {
    Software,
    Probe,
    Auto,
}

pub(super) fn report(timing: &RenderTiming, elapsed: f64, before: GopStats, after: GopStats, route: Route) -> Result<(), String> {
    let movie = timing.movie.as_deref().ok_or("missing movie evidence")?;
    let hardware = matches!(movie.choice, EncoderChoice::LiveProbeAccepted | EncoderChoice::PreparedSettingsAccepted) && movie.probe.is_some();
    let expected = match route {
        Route::Software => movie.choice == EncoderChoice::BuiltInDefault && movie.probe.is_none(),
        Route::Probe => hardware,
        // Auto must expose an ordinary software decline to the caller. A
        // hardware result requires the installed table's exact live key.
        Route::Auto => {
            (hardware && movie.probe.is_some_and(|probe| probe.pair_key.is_some()))
                || (movie.probe.is_none()
                    && matches!(movie.choice, EncoderChoice::BuiltInDefault | EncoderChoice::OpenDeclined | EncoderChoice::DeclinedBeforeDispatch))
        }
    };
    if timing.frames == 0 || timing.reused_frames != 0 || timing.gpu_fallback_frames != 0 || !expected {
        return Err(format!("refusing fallback, reuse or unexpected encoder evidence: {}", timing.encoder));
    }
    let packets = after.decoded.checked_sub(before.decoded).ok_or("packet counter reset")?;
    let pictures = after.frames.checked_sub(before.frames).ok_or("picture counter reset")?;
    let seeks = after.seeks.checked_sub(before.seeks).ok_or("seek counter reset")?;
    if after.draft != before.draft {
        return Err("unexpected draft pictures during export".into());
    }
    let calibration_key = movie.probe.and_then(|p| p.pair_key).map(|key| format!("{key:016x}"));
    // The legacy decoded fields counted packet feeds. Preserve that meaning
    // for existing consumers and name the two counters explicitly going forward.
    let packets_per_output = packets as f64 / timing.frames as f64;
    let mut row = json!({
        "renderer_identity":renderer_identity(&timing.renderer),
        "stages_s": {
            "job": timing.wall_seconds, "render": timing.render_seconds,
            "encode": timing.encode_seconds, "write": timing.write_seconds,
            "audio": timing.audio_seconds, "encode_write": timing.encode_write_seconds
        },
        "calibration_key":calibration_key,
        "frames":timing.frames, "render_call_s":elapsed, "encoder":encoder_identity(&timing.encoder),
        "encoder_report":timing.encoder, "renderer":timing.renderer,
        "choice":movie.choice, "probe":movie.probe, "seeks":seeks,
        "decoded":packets, "decoded_per_output":packets_per_output,
        "packets":packets, "packets_per_output":packets_per_output,
        "pictures":pictures, "pictures_per_output":pictures as f64 / timing.frames as f64
    });
    if matches!(route, Route::Auto)
        && let Some(helper) = effectcraft_helper_host::video::find_video_helper()
    {
        // Outside render_call_s. This is a route check, never a timing trial.
        row["installed_helper_sha256"] = json!(fingerprint(&helper)?);
        let table = helper.with_file_name("effectcraft-hardware-v1.json");
        if table.is_file() {
            row["installed_table_sha256"] = json!(fingerprint(&table)?);
        }
    }
    println!("{row}");
    Ok(())
}

struct Trial<'a> {
    project: &'a str,
    comp: &'a str,
    format: &'a str,
    bitrate: &'a str,
    directory: &'a Path,
}

impl Trial<'_> {
    fn export(&self, api: &str, name: &str) -> Result<Value, String> {
        let path = self.directory.join(format!("{name}.mp4"));
        let (mode, helper) = match api {
            "-" => ("--control", "-"),
            "auto" => ("--auto", "-"),
            _ => ("--probe", api),
        };
        let output = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .args([mode, helper, self.project, self.comp])
            .arg(&path)
            .args([self.format, self.bitrate])
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!("{name} failed: {}", String::from_utf8_lossy(&output.stderr)));
        }
        let mut row: Value = serde_json::from_slice(&output.stdout).map_err(|e| format!("{name} invalid receipt: {e}"))?;
        // An ordinary Auto decline is valid for a route audit, but would
        // turn the fleet comparison into two software lanes.
        if api == "auto" && row["calibration_key"].is_null() {
            return Err(format!("{name} lost installed hardware: {}", row["encoder"]));
        }
        let bytes = path.metadata().map_err(|e| e.to_string())?.len();
        if bytes == 0 {
            return Err(format!("{name} produced an empty file"));
        }
        row["file_bytes"] = json!(bytes);
        row["run"] = json!(name);
        Ok(row)
    }
}

fn fingerprint(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = [0; 16384];
    let mut hash = Sha256::new();
    loop {
        let n = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&bytes[..n]);
    }
}

// describe_choice embeds measured milliseconds in the display label.
// Keep the decision, reason and adapter stable while retaining raw timings in the receipt.
fn renderer_identity(label: &str) -> String {
    if let Some((decision, measurements)) = label.split_once(": GPU ")
        && let Some((times, suffix)) = measurements.split_once(')')
        && times.contains(", CPU ")
    {
        return format!("{decision}){suffix}");
    }
    label.to_owned()
}

// Both --pair and the offline RD reducer compare "encoder" across runs.
// The host appends the validated queue report last. Keep the input count or
// queue policy, and retain the entire report separately for attribution.
// Unrecognized formats remain exact comparisons.
fn encoder_identity(label: &str) -> String {
    let Some((before_waits, _)) = label.rsplit_once(", host slot waits ") else {
        return label.to_owned();
    };
    if let Some((prefix, report)) = before_waits.rsplit_once(", AMF/QSV helper reported ")
        && let Some((inputs, counters)) = report.split_once(" inputs, ")
        && inputs.parse::<u64>().is_ok()
        && counters.contains(" reads ahead, ")
        && counters.ends_with(" ns")
    {
        return format!("{prefix}, AMF/QSV helper reported {inputs} inputs");
    }
    if let Some((prefix, report)) = before_waits.rsplit_once(", VT helper reported ")
        && let Some((policy, counters)) = report.split_once(", peak pending ")
        && counters.contains(", submit ")
        && let Some((mode, depth)) = policy.split_once(" depth ")
        && let Some((target, cap)) = depth.trim_end_matches(" (trial)").split_once('/')
        && let (Ok(target), Ok(cap)) = (target.parse::<u64>(), cap.parse::<u64>())
        && (1..=cap).contains(&target)
    {
        // Adaptive depth changes in response to queue pressure. Its cap and
        // mode are settings. Fixed depth must match exactly.
        if mode == "auto" {
            return format!("{prefix}, VT helper reported auto depth cap {cap}");
        }
        if mode == "fixed" && target == cap {
            return format!("{prefix}, VT helper reported {policy}");
        }
    }
    label.to_owned()
}

fn identity(row: &Value) -> Value {
    json!([row["frames"], renderer_identity(row["renderer"].as_str().unwrap_or_default()), row["encoder"], row["choice"], row["probe"]])
}

fn compare(solo: [&Value; 2], pair: [&Value; 2], wall: f64) -> Result<f64, String> {
    let frames = solo[0]["frames"].as_u64().filter(|&n| n > 0).ok_or("empty control")?;
    let seconds = |row: &Value| row["render_call_s"].as_f64().filter(|&s| s > 0.0).ok_or("invalid duration");
    for i in 0..2 {
        if solo[i]["frames"] != frames || identity(solo[i]) != identity(pair[i]) {
            return Err("frame count, renderer, encoder choice or probe changed between arms".into());
        }
    }
    pair_speedup([seconds(solo[0])?, seconds(solo[1])?, seconds(pair[0])?, seconds(pair[1])?, wall])
        .ok_or_else(|| "invalid duration or no demonstrated overlap between export calls".into())
}

// Keep timing-only experiments useful when a generation is absent, but
// never hand the operator an installable-looking profile for an alias.
fn trial_profile(keys: Option<[Option<String>; 2]>, seconds: Vec<Value>) -> Option<Value> {
    let [Some(a), Some(b)] = keys? else { return None };
    (a != b).then(|| json!({"keys":[a,b], "seconds":seconds}))
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [a, b, project, comp, format, bitrate, directory] = args else {
        return Err("usage: hardware_export --pair API-probe=PATH API-probe=PATH PROJECT COMP h264|hevc KBPS NEW_DIRECTORY".into());
    };
    adapter(a)?;
    adapter(b)?;
    if !matches!(format.as_str(), "h264" | "hevc") || !matches!(bitrate.parse::<u32>(), Ok(1..)) {
        return Err("expected h264 or hevc and positive kbps".into());
    }
    let directory = Path::new(directory);
    let project_hash = fingerprint(Path::new(project))?;
    std::fs::create_dir(directory).map_err(|e| format!("need a fresh output directory: {e}"))?;
    let trial = Trial { project, comp, format, bitrate, directory };
    let mut ratios = Vec::new();
    let mut seconds = Vec::new();
    let mut keys = None;
    let mut providers = None;
    for i in 0..5 {
        let [first, second] = if i % 2 == 0 { [a, b] } else { [b, a] };
        let controls = || -> Result<_, String> { Ok([trial.export(first, &format!("{i}-solo-1"))?, trial.export(second, &format!("{i}-solo-2"))?]) };
        let concurrent = || -> Result<_, String> {
            let start = Instant::now();
            let rows = std::thread::scope(|scope| {
                let left = std::thread::Builder::new().spawn_scoped(scope, || trial.export(first, &format!("{i}-pair-1"))).map_err(|e| e.to_string())?;
                let right = trial.export(second, &format!("{i}-pair-2"));
                Ok::<_, String>([left.join().map_err(|_| "export worker panicked")??, right?])
            })?;
            Ok((rows, start.elapsed().as_secs_f64()))
        };
        let (mut solo, (mut pair, wall)) = if i % 2 == 0 {
            (controls()?, concurrent()?)
        } else {
            let runs = concurrent()?;
            (controls()?, runs)
        };
        let ratio = compare(solo.each_ref(), pair.each_ref(), wall)?;
        ratios.push(ratio);
        // Undo the alternating launch order before recording the table.
        let a = i % 2;
        let b = 1 - a;
        let ordered = [identity(&solo[a]), identity(&solo[b])];
        if providers.as_ref().is_some_and(|prior| prior != &ordered) || fingerprint(Path::new(project))? != project_hash {
            return Err("project or provider evidence changed during trial".into());
        }
        providers = Some(ordered);
        // Keep file verification outside both clocks. Hardware bitstreams may
        // legitimately vary. Preserve the exact identity for independent scoring.
        for row in solo.iter_mut().chain(&mut pair) {
            let name = row["run"].as_str().ok_or("missing trial output name")?;
            let movie = directory.join(format!("{name}.mp4"));
            row["file_sha256"] = json!(fingerprint(&movie)?);
        }
        let current = [a, b].map(|j| solo[j]["probe"]["pair_key"].as_u64().map(|key| format!("{key:016x}")));
        if keys.as_ref().is_some_and(|prior| prior != &current) {
            return Err("device or settings generation changed during trial".into());
        }
        keys = Some(current);
        seconds.push(json!([solo[a]["render_call_s"], solo[b]["render_call_s"], pair[a]["render_call_s"], pair[b]["render_call_s"], wall]));
        println!("{}", json!({"round":i, "a_first":i%2==0, "controls":solo, "pair":pair, "pair_wall_s":wall, "throughput_vs_best_single":ratio}));
    }
    ratios.sort_by(f64::total_cmp);
    let summary = json!({
        "project_sha256":project_hash, "format":format, "kbps":bitrate,
        "median_throughput_vs_best_single":ratios[2], "minimum_pair_speedup":MIN_PAIR_SPEEDUP,
        "throughput_gate_passed":ratios[2] >= MIN_PAIR_SPEEDUP, "quality_verified":false, "engine_count_verified":false,
        "pair_trial":trial_profile(keys, seconds)
    });
    println!("{summary}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_only_runs_cannot_produce_a_pair_profile() {
        let a = Some("000000000000000a".to_owned());
        let b = Some("000000000000000b".to_owned());
        assert!(trial_profile(Some([a.clone(), None]), vec![]).is_none());
        assert!(trial_profile(Some([a.clone(), a.clone()]), vec![]).is_none());
        assert!(trial_profile(Some([a, b]), vec![]).is_some());
    }

    #[test]
    fn timing_noise_is_not_a_renderer_change() {
        let label = "Software Rendering (measured on the first frames: GPU 11.2 ms/frame, CPU 5.2 ms/frame); attached GPU adapter: A";
        let key = renderer_identity(label);
        assert_eq!(key, renderer_identity(&label.replace("11.2", "12.6")));
        assert_ne!(key, renderer_identity(&label.replace("adapter: A", "adapter: B")));
        assert_ne!(key, renderer_identity(&label.replace("Software Rendering", "GPU Acceleration")));
    }

    #[test]
    fn queue_timings_vary_without_changing_the_encoder_or_its_controls() {
        let amf = "AMF, VBR request 4000 kbps, AMF/QSV helper reported 30 inputs, 3 reads ahead, write waits 12 ns, host slot waits 2 (18 ns)";
        let key = encoder_identity(amf);
        assert_eq!(key, encoder_identity(&amf.replace("12 ns", "34 ns").replace("3 reads", "7 reads")));
        for (from, to) in [("AMF,", "QSV,"), ("4000", "5000"), ("30 inputs", "29 inputs")] {
            assert_ne!(key, encoder_identity(&amf.replace(from, to)));
        }
        let vt = "VT, VT helper reported auto depth 2/4 (trial), peak pending 2, submit 123 ns, host slot waits 2 (18 ns)";
        let key = encoder_identity(vt);
        assert_eq!(key, encoder_identity(&vt.replace("2/4 (trial)", "1/4").replace("123 ns", "456 ns")));
        assert_ne!(key, encoder_identity(&vt.replace("2/4", "2/8")));
        assert_ne!(key, encoder_identity(&vt.replace("auto depth 2/4 (trial)", "fixed depth 4/4")));
        let unknown = "another provider, host slot waits 2 (18 ns)";
        assert_eq!(encoder_identity(unknown), unknown);
    }

    #[test]
    fn slower_provider_cannot_inflate_the_gain_or_hide_missing_work() {
        let fast = json!({"frames":60, "render_call_s":2.0, "renderer":"cpu", "probe":{"checked_packets":3}});
        let mut slow = fast.clone();
        slow["render_call_s"] = json!(9.0);
        let both = [&fast, &slow];
        assert!(compare(both, both, 9.5).unwrap() < 1.0);
        assert!(compare(both, both, 11.0).is_err());
        assert!(compare(both, both, 8.5).is_err(), "pair wall omitted part of a render call");
        let mut changed = slow.clone();
        changed["choice"] = json!("other");
        assert!(compare(both, [&fast, &changed], 9.5).is_err());
        let mut short = fast.clone();
        short["frames"] = json!(59);
        assert!(compare(both, [&short, &slow], 9.5).is_err());
    }
}
