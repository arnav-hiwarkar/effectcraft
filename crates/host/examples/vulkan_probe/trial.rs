//! One CPU control and one compute candidate for the same immutable input.
//! Publish at most one complete verified movie, never a prefix from either.
use std::fs;
use std::path::Path;
use std::time::Instant;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::codec::{Clip, Codec};
use crate::program::{Program, listed};

const USAGE: &str = "usage: vulkan_probe prores|ffv1 WIDTH HEIGHT [FRAMES INPUT.yuv [NEW_OUTPUT]]";
const MAX_PLANE_MAE: f64 = 32.0;

struct Movie {
    name: &'static str,
    worst: f64,
    receipt: Value,
}

fn measure(dir: &Path, clip: &Clip, count: usize, name: &'static str, encode: impl FnOnce() -> Result<()>) -> Result<Movie> {
    let start = Instant::now();
    encode()?;
    let elapsed = start.elapsed().as_secs_f64();
    let path = dir.join(name);
    let bytes = path.metadata()?.len();
    let start = Instant::now();
    let worst = clip.verify(&path, count)?;
    if worst > MAX_PLANE_MAE {
        return Err("ProRes reconstruction exceeded the absolute error guard".into());
    }
    let receipt = json!({
        "frames": count,
        "file_bytes": bytes,
        "encode_mux_seconds": elapsed,
        "encode_mux_fps": count as f64 / elapsed,
        "verify_seconds": start.elapsed().as_secs_f64(),
        "worst_frame_plane_mae_10bit": worst,
    });
    Ok(Movie { name, worst, receipt })
}

fn candidate(dir: &Path, clip: &Clip, baseline: &Movie, report: &mut Value) -> Result<Movie> {
    report["helper_stage"] = json!("pin");
    let start = Instant::now();
    let program = Program::load()?;
    report["helper_sha256"] = json!(program.digest);
    report["device_index"] = json!(program.device);
    report["helper_stage"] = json!("inventory");
    let work = dir.join("helper");
    fs::create_dir(&work)?;
    let list = program.inventory(&work)?;
    report["inventory_seconds"] = json!(start.elapsed().as_secs_f64());
    for name in ["prores_vulkan", "ffv1_vulkan", "av1_vulkan"] {
        report["listed"][name] = json!(listed(&list, name));
    }
    if !listed(&list, clip.codec.encoder()) {
        return Err("requested Vulkan encoder absent from helper inventory".into());
    }

    // Probe the requested size and format. Do not infer support at UHD from
    // a thumbnail or pass off a decoder advertisement as a live encoder.
    report["helper_stage"] = json!("stage_input");
    let start = Instant::now();
    fs::write(work.join("input.yuv"), &clip.bytes)?;
    report["stage_input_seconds"] = json!(start.elapsed().as_secs_f64());
    let attempt = |name: &'static str, count| measure(&work, clip, count, name, || program.encode(&work, clip, count, name));
    report["helper_stage"] = json!("one_frame");
    let probe = attempt("probe.bin", 1)?;
    report["probe"] = probe.receipt.clone();
    let limit = baseline.worst + 2.0;
    if probe.worst > limit {
        return Err("one-picture ProRes reconstruction exceeded the error guard".into());
    }
    let movie = if clip.frames() == 1 {
        probe
    } else {
        report["helper_stage"] = json!("full_clip");
        attempt("candidate.bin", clip.frames())?
    };
    if movie.worst > limit {
        return Err("ProRes reconstruction exceeded the error guard".into());
    }
    fs::rename(work.join(movie.name), dir.join(movie.name))?;
    report["helper_stage"] = json!("verified");
    Ok(movie)
}

fn select(
    dir: &Path,
    clip: &Clip,
    report: &mut Value,
    try_helper: impl FnOnce(&Path, &Clip, &Movie, &mut Value) -> Result<Movie>,
) -> Result<Movie> {
    let cpu = measure(dir, clip, clip.frames(), "native.bin", || clip.native(&dir.join("native.bin")))?;
    report["native"] = cpu.receipt.clone();
    let start = Instant::now();
    let result = try_helper(dir, clip, &cpu, report);
    report["helper_trial_seconds"] = json!(start.elapsed().as_secs_f64());
    match result {
        Ok(movie) => {
            report["selected"] = json!(clip.codec.encoder());
            report["candidate"] = movie.receipt.clone();
            Ok(movie)
        }
        Err(reason) => {
            report["selected"] = json!("native_cpu");
            report["fallback_reason"] = json!(reason.to_string());
            Ok(cpu)
        }
    }
}

pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [codec, width, height, rest @ ..] = args.as_slice() else { return Err(USAGE.into()) };
    let codec = match codec.as_str() {
        "prores" => Codec::ProRes,
        "ffv1" => Codec::Ffv1,
        _ => return Err(USAGE.into()),
    };
    let (input, output) = match rest {
        [] => (None, None),
        [frames, input] => (Some((frames.parse()?, Path::new(input))), None),
        [frames, input, output] => (Some((frames.parse()?, Path::new(input))), Some(Path::new(output))),
        _ => return Err(USAGE.into()),
    };
    let scratch = match output {
        Some(path) => {
            if path.extension().is_none_or(|e| e != codec.extension()) {
                return Err(format!("expected a .{} destination", codec.extension()).into());
            }
            let dest = std::path::absolute(path)?;
            tempfile::tempdir_in(dest.parent().ok_or("missing output parent")?)?
        }
        None => tempfile::tempdir()?,
    };
    let dir = scratch.path();
    let start = Instant::now();
    let clip = Clip::new(codec, width.parse()?, height.parse()?, input)?;
    let mut report = json!({
        "requested": codec.encoder(),
        "width": clip.width, "height": clip.height, "frames": clip.frames(),
        "input": "yuv422p10le", "fps": 25, "input_bytes": clip.bytes.len(),
        "source_sha256": format!("{:x}", Sha256::digest(&clip.bytes)),
        "synthetic": input.is_none(), "transport": "host file and hwupload",
        "resident": false, "physical_gpu_confirmed": false,
    });
    report["prepare_seconds"] = json!(start.elapsed().as_secs_f64());
    let movie = select(dir, &clip, &mut report, candidate)?;
    if let Some(path) = output {
        // Same filesystem, atomic creation and no overwrite. Private stages
        // disappear with the directory, including all partial helper outputs.
        fs::hard_link(dir.join(movie.name), path)?;
    }
    report["published"] = json!(output.is_some());
    report["experiment_seconds"] = json!(start.elapsed().as_secs_f64());
    println!("{report}");
    Ok(())
}

#[test]
fn short_helper_movie_leaves_complete_native_fallback() -> Result<()> {
    for codec in [Codec::ProRes, Codec::Ffv1] {
        let scratch = tempfile::tempdir()?;
        let mut clip = Clip::new(codec, 128, 64, None)?;
        clip.bytes.extend_from_within(..);
        // A distinguishable second picture catches a duplicated first sample.
        let second = clip.bytes.len() / 2;
        clip.bytes[second..second + 128 * 64 * 2].fill(0);
        let mut report = json!({});
        let selected = select(scratch.path(), &clip, &mut report, |dir, source, _, _| {
            let short = Clip::new(codec, 128, 64, None)?;
            measure(dir, source, source.frames(), "partial.bin", || short.native(&dir.join("partial.bin")))
        })?;
        assert_eq!(report["selected"], "native_cpu");
        assert!(report["fallback_reason"].is_string());
        let decoded = clip.verify(&scratch.path().join(selected.name), clip.frames())?;
        assert!(decoded < 32.0);
    }
    Ok(())
}
