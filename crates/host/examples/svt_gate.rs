//! Offline, one preset and pinned build per JSON report. See docs/tessera/astra20-svt.md.
//! A pass qualifies supplied measurements only. It cannot install or enable a helper.

use std::process::ExitCode;

use serde_json::Value;

// Use exactly the decoded software ladder's cubic integrator and overlap policy.
// This example also runs on platforms where the Linux provider is unavailable.
#[path = "../../../helpers/software/src/bin/software-bd/curve.rs"]
#[allow(dead_code)] // shared with software-bd, which uses more of it than this gate
mod curve;
#[path = "svt_gate/encoder.rs"]
mod encoder;
use curve::Point;

const SCENES: [(&str, u64); 12] = [
    ("demo", 300),
    ("title", 180),
    ("cards", 90),
    ("moving", 60),
    ("grid", 60),
    ("footage", 60),
    ("fractal", 30),
    ("three", 30),
    ("mattes", 30),
    ("mblur", 30),
    ("moving4k", 30),
    ("cards4k", 30),
];

type Result<T> = std::result::Result<T, &'static str>;

fn positive(v: &Value) -> Result<u64> {
    v.as_u64().filter(|&x| x != 0).ok_or("expected a positive integer")
}

fn hash(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("missing SHA-256")
}

fn median(v: &Value) -> Result<u64> {
    let times = v.as_array().filter(|a| a.len() == 5).ok_or("expected five cold wall times")?;
    let mut ns = times.iter().map(positive).collect::<Result<Vec<_>>>()?;
    ns.sort_unstable();
    Ok(ns[2])
}

fn point(v: &Value, backend: &str, source: &str) -> Result<Point> {
    if v["backend"] != backend || v["source"] != source || v["verified"] != true {
        return Err("wrong source, fallback, or unverified run");
    }
    let mut db = [0.; 3];
    for (out, key) in db.iter_mut().zip(["y", "u", "v"]) {
        *out = v[key].as_f64().filter(|&x| x > 0. && x <= 200.).ok_or("expected finite pooled plane PSNR")?;
    }
    let kbps = positive(&v["kbps"])?;
    if !(50..=100_000).contains(&kbps) {
        return Err("target outside the shared encoder range");
    }
    Ok(Point {
        target: kbps as u32,
        bytes: positive(&v["video_bytes"])?,
        // Both integrators use only ratios. Keep the same nanosecond scale on
        // both sides instead of rounding sub-microsecond timing differences.
        micros: Some(median(&v["wall_ns"])?),
        quality: db.to_vec(),
    })
}

fn curve(v: &Value, backend: &str, source: &str) -> Result<Vec<Point>> {
    let rows = v.as_array().filter(|a| a.len() >= 4).ok_or("need four or more rate points")?;
    rows.iter().map(|v| point(v, backend, source)).collect()
}

// Integrate piecewise linear log payload and log wall time, clipped to the
// same quality interval. Identical durations make video bytes a rate proxy.
fn means(points: &[Point], plane: usize, lo: f64, hi: f64) -> Result<[f64; 2]> {
    let mut total = [0.; 2];
    for pair in points.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (x, y) = (a.quality[plane], b.quality[plane]);
        let (l, h) = (x.max(lo), y.min(hi));
        if l < h {
            let t = ((l - x) + (h - x)) / (2. * (y - x));
            let weight = (h - l) / (hi - lo);
            let interpolate = |a: u64, b: u64| (1. - t) * (a as f64).ln() + t * (b as f64).ln();
            total[0] += weight * interpolate(a.bytes, b.bytes);
            total[1] += weight * interpolate(a.micros.ok_or("missing time")?, b.micros.ok_or("missing time")?);
        }
    }
    Ok(total)
}

// Log speed (conservative across planes) and log rate ratios Y/U/V.
fn compare(name: &str, base: &[Point], svt: &[Point]) -> Result<[f64; 4]> {
    if base.len() != svt.len() || base.iter().zip(svt).any(|(a, b)| a.target != b.target) {
        return Err("different bitrate sweeps");
    }
    let mut result = [f64::INFINITY; 4];
    for plane in 0..3 {
        let span = |curve: &[Point]| (curve[0].quality[plane], curve[curve.len() - 1].quality[plane]);
        let cubic = curve::compare(base, svt, plane)?;
        let (lo, hi) = (cubic.low, cubic.high);
        let ((a, b), (c, d)) = (span(base), span(svt));
        if hi - lo < 0.5 * (b - a).max(d - c) {
            return Err("insufficient quality overlap");
        }
        let [bytes, time] = means(base, plane, lo, hi)?;
        let [new_bytes, new_time] = means(svt, plane, lo, hi)?;
        let timing = cubic.time.ok_or("missing cubic time")?;
        println!(
            "{name} {} fitted peak rate {:+.3}% at {:.4} dB, minimum speed {:.4}x at {:.4} dB",
            ["Y", "U", "V"][plane],
            cubic.rate.peak_log.exp_m1() * 100.0,
            cubic.rate.peak_quality,
            (-timing.peak_log).exp(),
            timing.peak_quality
        );
        // Take the worse mean per scene and plane before aggregation.
        result[0] = result[0].min(time - new_time).min(-timing.mean_log);
        result[plane + 1] = (new_bytes - bytes).max(cubic.rate.mean_log);
    }
    Ok(result)
}

fn scene(v: &Value, name: &str, frames: u64, backend: &str) -> Result<[f64; 4]> {
    let uhd = name.ends_with("4k");
    let (w, h) = if uhd { (3840, 2160) } else { (1920, 1080) };
    if v["width"] != w || v["height"] != h || v["frames"] != frames {
        return Err("wrong geometry or duration");
    }
    if uhd && u128::from(median(&v["helper_encode_ns"])?) * 10 > u128::from(median(&v["direct_encode_ns"])?) * 11 {
        return Err("4K transport overhead exceeds 10%");
    }
    // Compare the same renderer work with the patched native encoder and
    // with the helper active. Keep the timings separate from export wall.
    if u128::from(median(&v["svt_render_ns"])?) * 100 > u128::from(median(&v["native_render_ns"])?) * 105 {
        return Err("renderer slowdown exceeds 5%");
    }
    let source = hash(&v["source"])?;
    let native = curve(&v["native"], "native", source)?;
    let candidate = curve(&v["svt"], backend, source)?;
    compare(name, &native, &candidate)
}

fn report(label: &str, row: [f64; 4]) {
    let [speed, y, u, v] = row;
    println!("{label:12} {:.4}x  BD Y/U/V {:+.3}% {:+.3}% {:+.3}%", speed.exp(), y.exp_m1() * 100., u.exp_m1() * 100., v.exp_m1() * 100.);
}

fn gate(input: &Value) -> Result<bool> {
    let preset = input["preset"].as_u64().filter(|&p| matches!(p, 4 | 6 | 8 | 10)).ok_or("unknown preset")?;
    let backend = format!("svt-shm-p{preset}@sha256:{}", hash(&input["helper"])?);
    println!("{} on app {} with evidence {}", backend, hash(&input["app"])?, hash(&input["evidence"])?);
    for key in ["decode", "seek", "metadata", "audio", "faults", "effective_settings", "paired_cold", "slot_reuse"] {
        if input["proof"][key] != true {
            return Err("incomplete or failed independent validation");
        }
    }
    for name in ["alpha", "deep", "odd"] {
        if !matches!(input["controls"][name].as_str(), Some("declined" | "verified-fallback")) {
            return Err("missing or failed refusal control");
        }
    }
    let data = input["scenes"].as_object().filter(|m| m.len() == SCENES.len()).ok_or("incomplete or unexpected corpus")?;
    let mut sources = std::collections::HashSet::new();
    let mut total = [0.; 4];
    let mut worst = [f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (name, frames) in SCENES {
        let v = data.get(name).ok_or("missing required scene")?;
        if !sources.insert(hash(&v["source"])?.to_ascii_lowercase()) {
            return Err("repeated source across corpus");
        }
        let row = scene(v, name, frames, &backend).inspect_err(|_| eprintln!("invalid scene {name}"))?;
        report(name, row);
        for (i, value) in row.into_iter().enumerate() {
            total[i] += value / SCENES.len() as f64;
            worst[i] = if i == 0 { worst[i].min(value) } else { worst[i].max(value) };
        }
    }
    report("geomean", total);
    report("worst", worst);
    // Tolerance only for roundoff in log differences at inclusive boundaries.
    let meets = |row: [f64; 4], speed: f64, rate: f64| row[0] >= speed.ln() - 1e-12 && row[1..].iter().all(|&x| x <= rate.ln() + 1e-12);
    Ok(meets(total, 1.5, 1.02) && meets(worst, 0.9, 1.05))
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let encoder_only = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--encoder" => true,
        _ => {
            eprintln!("usage: svt_gate [--encoder]");
            return ExitCode::from(2);
        }
    };
    let input = serde_json::from_reader(std::io::stdin().lock()).map_err(|_| "invalid JSON report");
    match input.and_then(|v| if encoder_only { encoder::gate(&v) } else { gate(&v) }) {
        Ok(true) if encoder_only => {
            println!("REVIEW encoder-only result for this source. Whole export and perceptual checks still required.");
            ExitCode::SUCCESS
        }
        Ok(true) => {
            println!("PASS for this measured preset and build only");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            eprintln!("HOLD speed or BD-rate outside budget");
            ExitCode::FAILURE
        }
        Err(why) => {
            eprintln!("HOLD {why}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn evidence() -> Value {
        let pin = "ab".repeat(32);
        let backend = format!("svt-shm-p8@sha256:{pin}");
        let mut input = json!({
            "preset":8, "helper":pin, "app":"cd".repeat(32), "evidence":"ef".repeat(32),
            "proof":{"decode":true,"seek":true,"metadata":true,"audio":true,"faults":true,"effective_settings":true,"paired_cold":true,"slot_reuse":true},
            "controls":{"alpha":"declined","deep":"verified-fallback","odd":"declined"}, "scenes":{}
        });
        for (index, (name, frames)) in SCENES.into_iter().enumerate() {
            let uhd = name.ends_with("4k");
            let source = format!("{index:064x}");
            let points = |provider: &str, ns: u64, size: u64| {
                (1u64..=5)
                    .map(|i| {
                        json!({
                            "source":source,"backend":provider,"verified":true,"kbps":i*1000,"video_bytes":size*i,
                            "wall_ns":[ns,ns,ns,ns,ns],"y":30+i,"u":31+i,"v":32+i
                        })
                    })
                    .collect::<Vec<_>>()
            };
            input["scenes"][name] = json!({
                "frames":frames, "width":if uhd {3840} else {1920}, "height":if uhd {2160} else {1080},
                "source":source, "native":points("native",150,1000), "svt":points(&backend,100,1020),
                "native_render_ns":[20,20,20,20,20], "svt_render_ns":[21,21,21,21,21],
                "helper_encode_ns":[11,11,11,11,11], "direct_encode_ns":[10,10,10,10,10]
            });
        }
        input
    }

    #[test]
    fn holds_a_single_slow_scene_and_chroma_loss_even_when_luma_matches() {
        let mut input = evidence();
        assert_eq!(gate(&input), Ok(true));
        for point in input["scenes"]["demo"]["svt"].as_array_mut().unwrap() {
            point["wall_ns"] = json!([200, 200, 200, 200, 200]);
        }
        assert_eq!(gate(&input), Ok(false));
        let mut input = evidence();
        for point in input["scenes"]["grid"]["svt"].as_array_mut().unwrap() {
            point["v"] = json!(point["v"].as_f64().unwrap() - 0.5);
        }
        assert_eq!(gate(&input), Ok(false));
    }

    #[test]
    fn fast_encode_cannot_hide_renderer_contention_or_changed_targets() {
        let mut input = evidence();
        input["scenes"]["title"]["svt_render_ns"] = json!([20, 22, 22, 20, 22]);
        assert_eq!(gate(&input), Err("renderer slowdown exceeds 5%"));
        let mut input = evidence();
        input["scenes"]["demo"]["svt"][2]["kbps"] = json!(3001);
        assert_eq!(gate(&input), Err("different bitrate sweeps"));
    }

    #[test]
    fn small_losses_across_all_scenes_can_fail_the_corpus_budget() {
        for (field, value) in [("video_bytes", 1030), ("wall_ns", 101)] {
            let mut input = evidence();
            for (name, _) in SCENES {
                for (i, point) in input["scenes"][name]["svt"].as_array_mut().unwrap().iter_mut().enumerate() {
                    point[field] = if field == "video_bytes" { json!(value * (i + 1)) } else { json!(vec![value; 5]) };
                }
            }
            assert_eq!(gate(&input), Ok(false));
        }
    }

    #[test]
    fn holds_on_sparse_overlap_or_missing_slot_ownership_proof() {
        let mut input = evidence();
        input["proof"]["slot_reuse"] = json!(false);
        assert!(gate(&input).is_err());
        let mut input = evidence();
        for p in input["scenes"]["moving"]["svt"].as_array_mut().unwrap() {
            // More than half the span overlaps, but only three samples per curve.
            p["u"] = json!(p["u"].as_f64().unwrap() + 1.1);
        }
        assert!(gate(&input).is_err());
    }

    #[test]
    fn cubic_rate_can_veto_a_linear_pass() {
        let mut input = evidence();
        for (name, _) in SCENES {
            for (i, p) in input["scenes"][name]["svt"].as_array_mut().unwrap().iter_mut().enumerate() {
                // The linear log ratio is ln(1.08)/4, just inside the 2% budget.
                // The cubic endpoint slope increases the area of this bump.
                p["video_bytes"] = json!(if i == 1 { 2160 } else { 1000 * (i + 1) });
            }
        }
        assert_eq!(gate(&input), Ok(false));
    }

    #[test]
    fn rejects_fallback_mixed_pins_and_extrapolation() {
        let mut input = evidence();
        input["controls"]["odd"] = json!("accelerated");
        assert!(gate(&input).is_err());
        input["controls"]["odd"] = json!("declined");
        input["scenes"]["demo"]["svt"][0]["backend"] = json!("native");
        assert!(gate(&input).is_err());
        let mut input = evidence();
        for point in input["scenes"]["demo"]["svt"].as_array_mut().unwrap() {
            point["y"] = json!(point["y"].as_f64().unwrap() + 3.);
        }
        assert!(gate(&input).is_err());
    }
}
