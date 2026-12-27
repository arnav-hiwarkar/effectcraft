//! Single-scene diagnostic fed by bench/export-pair/main10_rd.py.
//! Optional process wall times from hardware_rd.py use the same common interval.
#[path = "software-bd/curve.rs"]
mod curve;

use std::io::{self, BufRead};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let timed = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--wall-us" => true,
        _ => return Err("expected optional --wall-us".into()),
    };
    let mut arms = [Vec::new(), Vec::new()];
    for line in io::stdin().lock().lines() {
        let line = line?;
        let mut fields = line.split_whitespace();
        let arm = match fields.next() {
            Some("base") => 0,
            Some("head") => 1,
            _ => return Err("expected base or head".into()),
        };
        let target = fields.next().ok_or("missing target")?.parse::<u32>()?;
        let bytes = fields.next().ok_or("missing payload size")?.parse::<u64>()?;
        let micros = if timed {
            let us = fields.next().ok_or("missing process wall time")?.parse::<u64>()?;
            if us == 0 {
                return Err("zero process wall time".into());
            }
            Some(us)
        } else {
            None
        };
        let quality = fields.map(str::parse::<f64>).collect::<Result<Vec<_>, _>>()?;
        if target == 0 || bytes == 0 || quality.len() != 5 || quality[3..].iter().any(|v| !(0.0..=100.0).contains(v)) {
            return Err("invalid target, size or score".into());
        }
        arms[arm].push(curve::Point { target, bytes, quality, micros });
    }
    if arms[0].iter().map(|p| p.target).ne(arms[1].iter().map(|p| p.target)) {
        return Err("incomplete ladder".into());
    }
    let mut rows = Vec::new();
    for (plane, name) in ["Y", "U", "V", "VMAF", "VMAF-worst-5pct"].iter().enumerate() {
        let delta = curve::compare(&arms[0], &arms[1], plane)?;
        let rate = delta.rate;
        let mean = 100.0 * rate.mean_log.exp_m1();
        let peak = 100.0 * rate.peak_log.exp_m1();
        if timed {
            let wall = delta.time.ok_or("incomplete timing")?;
            // Machine-readable columns for the paired hardware runner.
            rows.push(format!(
                "{name} {} {} {mean} {peak} {} {}",
                delta.low, delta.high, (-wall.mean_log).exp(), (-wall.peak_log).exp()
            ));
            continue;
        }
        rows.push(format!(
            "{name} {:.6}..{:.6} BD-rate {mean:+.6}% worst {peak:+.6}% at {:.6}",
            delta.low, delta.high, rate.peak_quality
        ));
    }
    println!("{}", rows.join("\n"));
    Ok(())
}
