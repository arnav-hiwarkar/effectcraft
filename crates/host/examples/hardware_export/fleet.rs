//! Fixed-work, cold-process crossover. Each lane owns at most one child.
//! Independent movies only: never splice streams from different encoders.
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use super::{MIN_PAIR_SPEEDUP, Trial, adapter, fingerprint, identity};

const JOBS: usize = 8;

struct Batch {
    rows: Vec<(usize, Value)>,
    wall: f64,
}

fn batch(trial: &Trial<'_>, lanes: &[(usize, &str)], prefix: &str) -> Result<Batch, String> {
    // Reserve one job per provider, then let the first free lane pull.
    let next = AtomicUsize::new(lanes.len());
    let start = Instant::now();
    let rows = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for (first, &(lane, api)) in lanes.iter().enumerate() {
            let next = &next;
            let worker = move || {
                let mut rows = Vec::new();
                let mut job = first;
                while job < JOBS {
                    let row = trial.export(api, &format!("{prefix}-{job}"))?;
                    rows.push((lane, row));
                    job = next.fetch_add(1, Ordering::Relaxed);
                }
                Ok::<_, String>(rows)
            };
            workers.push(std::thread::Builder::new().spawn_scoped(scope, worker).map_err(|e| e.to_string())?);
        }
        let mut rows = Vec::new();
        for worker in workers {
            rows.extend(worker.join().map_err(|_| "fleet worker panicked")??);
        }
        Ok::<_, String>(rows)
    })?;
    Ok(Batch { rows, wall: start.elapsed().as_secs_f64() })
}

fn score(controls: &[Batch], fleet: &Batch, providers: &[Value]) -> Result<f64, String> {
    let mut keys = std::collections::HashSet::new();
    for arm in controls {
        if let Some(key) = arm.rows.first().and_then(|(_, row)| row["probe"]["pair_key"].as_u64())
            && !keys.insert(key)
        {
            return Err("duplicate fleet calibration key".into());
        }
    }
    let frames = providers.first().and_then(|id| id[0].as_u64()).filter(|&n| n > 0).ok_or("empty control")?;
    let mut best = f64::INFINITY;
    for (index, arm) in controls.iter().chain([fleet]).enumerate() {
        if arm.rows.len() != JOBS || !arm.wall.is_finite() || arm.wall <= 0.0 {
            return Err("invalid fleet batch size or wall".into());
        }
        let mut calls = vec![0.0; providers.len()];
        for (lane, row) in &arm.rows {
            if (index < controls.len() && *lane != index) || row["frames"] != frames || providers.get(*lane) != Some(&identity(row)) {
                return Err("frame count, renderer, encoder or probe changed during fleet trial".into());
            }
            calls[*lane] += row["render_call_s"].as_f64().filter(|&s| s > 0.0).ok_or("invalid call duration")?;
        }
        if calls.iter().any(|&s| s > arm.wall) {
            return Err("batch wall excluded export time".into());
        }
        if index < controls.len() {
            best = best.min(arm.wall);
        } else if calls.contains(&0.0) || calls.iter().sum::<f64>() <= arm.wall {
            return Err("missing provider or no demonstrated overlap".into());
        }
    }
    Ok(best / fleet.wall)
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [project, comp, format, bitrate, directory, specs @ ..] = args else {
        return Err("usage: hardware_export --fleet PROJECT COMP h264|hevc KBPS NEW_DIRECTORY auto | API-probe=PATH [API-probe=PATH ...]".into());
    };
    if !(1..=3).contains(&specs.len()) || !matches!(format.as_str(), "h264" | "hevc") || !matches!(bitrate.parse::<u32>(), Ok(1..)) {
        return Err("expected 1–3 hardware providers, h264 or hevc and positive kbps".into());
    }
    for (i, spec) in specs.iter().enumerate() {
        // A single installed candidate gets a software control of its own.
        // Do not combine it with an explicit probe of potentially the same device.
        if specs.len() != 1 || spec != "auto" {
            adapter(spec)?;
        }
        if specs[..i].contains(spec) {
            return Err("duplicate fleet provider".into());
        }
    }
    let lanes: Vec<_> = std::iter::once("-").chain(specs.iter().map(String::as_str)).enumerate().collect();
    let directory = Path::new(directory);
    let project_hash = fingerprint(Path::new(project))?;
    std::fs::create_dir(directory).map_err(|e| format!("need a fresh output directory: {e}"))?;
    let trial = Trial { project, comp, format, bitrate, directory };
    let mut ratios = Vec::new();
    let mut providers = None;
    for round in 0..5 {
        let concurrent = || batch(&trial, &lanes, &format!("{round}-fleet"));
        let serial = || {
            let mut controls = Vec::new();
            for i in 0..lanes.len() {
                let lane = (round + i) % lanes.len();
                controls.push(batch(&trial, &lanes[lane..=lane], &format!("{round}-solo-{lane}"))?);
            }
            controls.rotate_right(round % lanes.len());
            Ok::<_, String>(controls)
        };
        let (mut controls, mut fleet) = if round % 2 == 0 {
            (serial()?, concurrent()?)
        } else {
            let fleet = concurrent()?;
            (serial()?, fleet)
        };
        let expected = providers.get_or_insert_with(|| controls.iter().filter_map(|arm| arm.rows.first().map(|(_, row)| identity(row))).collect::<Vec<_>>());
        let ratio = score(&controls, &fleet, expected)?;
        if fingerprint(Path::new(project))? != project_hash {
            return Err("project changed during trial".into());
        }
        for arm in controls.iter_mut().chain([&mut fleet]) {
            for (lane, row) in &mut arm.rows {
                let name = row["run"].as_str().ok_or("missing trial output name")?;
                row["file_sha256"] = json!(fingerprint(&directory.join(format!("{name}.mp4")))?);
                row["lane"] = json!(lane);
                println!("{row}");
            }
        }
        ratios.push(ratio);
        println!(
            "{}",
            json!({"round":round, "solo_batch_s":controls.iter().map(|c| c.wall).collect::<Vec<_>>(),
            "fleet_batch_s":fleet.wall, "throughput_vs_best_single":ratio})
        );
    }
    ratios.sort_by(f64::total_cmp);
    println!(
        "{}",
        json!({"project_sha256":project_hash, "comp":comp, "format":format, "kbps":bitrate,
        "jobs_per_batch":JOBS, "median_throughput_vs_best_single":ratios[2], "minimum_speedup":MIN_PAIR_SPEEDUP,
        "throughput_gate_passed":ratios[2] >= MIN_PAIR_SPEEDUP, "quality_verified":false, "engine_count_verified":false})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_straggler_and_contention_lose_against_the_fastest_whole_batch() {
        let row = |lane: usize, seconds: f64| (lane, json!({"frames":60,"encoder":lane,"render_call_s":seconds}));
        let solo = [5.0, 1.0, 2.0];
        let controls: Vec<_> = solo.iter().enumerate().map(|(lane, &s)| Batch { rows: vec![row(lane, s); JOBS], wall: s * JOBS as f64 + 0.1 }).collect();
        let providers: Vec<_> = controls.iter().map(|arm| identity(&arm.rows[0].1)).collect();
        let mut fleet = Batch { rows: [0, 1, 2, 1, 1, 2, 1, 1].map(|lane| row(lane, solo[lane])).to_vec(), wall: 5.2 };
        assert!(score(&controls, &fleet, &providers).unwrap() >= MIN_PAIR_SPEEDUP);
        fleet.wall = 7.5;
        assert!(score(&controls, &fleet, &providers).unwrap() < MIN_PAIR_SPEEDUP);
        fleet.rows[0] = row(0, 10.0);
        fleet.wall = 10.1;
        assert!(score(&controls, &fleet, &providers).unwrap() < 1.0);
        fleet.wall = 5.2;
        assert!(score(&controls, &fleet, &providers).is_err());
        fleet.wall = 20.0;
        assert!(score(&controls, &fleet, &providers).is_err());
        fleet.wall = 10.1;
        fleet.rows[1].1["frames"] = json!(59);
        assert!(score(&controls, &fleet, &providers).is_err());
    }
}
