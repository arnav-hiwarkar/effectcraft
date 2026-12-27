//! Single-scene diagnostic fed by bench/export-pair/main10_rd.py.
//! The common curve rules apply unchanged. No timing or promotion claim.
#[path = "software-bd/curve.rs"]
mod curve;

use std::io::{self, BufRead};

fn main() -> Result<(), Box<dyn std::error::Error>> {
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
        let quality = fields.map(str::parse::<f64>).collect::<Result<Vec<_>, _>>()?;
        if target == 0 || bytes == 0 || quality.len() != 5 || quality[3..].iter().any(|v| !(0.0..=100.0).contains(v)) {
            return Err("invalid target, size or score".into());
        }
        arms[arm].push(curve::Point { target, bytes, quality, micros: None });
    }
    if arms[0].iter().map(|p| p.target).ne(arms[1].iter().map(|p| p.target)) {
        return Err("incomplete ladder".into());
    }
    let mut rows = Vec::new();
    for (plane, name) in ["Y", "U", "V", "VMAF", "VMAF-worst-5pct"].iter().enumerate() {
        let delta = curve::compare(&arms[0], &arms[1], plane)?;
        if delta.time.is_some() {
            return Err("unexpected timing".into());
        }
        let rate = delta.rate;
        let mean = 100.0 * rate.mean_log.exp_m1();
        let peak = 100.0 * rate.peak_log.exp_m1();
        rows.push(format!(
            "{name} {:.6}..{:.6} BD-rate {mean:+.6}% worst {peak:+.6}% at {:.6}",
            delta.low, delta.high, rate.peak_quality
        ));
    }
    println!("{}", rows.join("\n"));
    Ok(())
}
