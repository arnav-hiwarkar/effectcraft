//! Print independent vt-rate-v1 arguments for one measured software reference.
//! No helper is started. See docs/tessera/proc-vt-intent.md.

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let usage = "usage: vt_sweep ABSOLUTE_HELPER_PATH REFERENCE_JSON [--quality-permille=700,800,...]";
    let (program, reference, quality) = match &args[..] {
        [program, reference] => (program, reference, None),
        [program, reference, opt] => (program, reference, Some(opt.to_str().and_then(|s| s.strip_prefix("--quality-permille=")).ok_or(usage)?)),
        _ => return Err(usage.into()),
    };
    let program = program.to_str().filter(|p| std::path::Path::new(p).is_absolute()).ok_or("expected an absolute helper path")?;
    let reference = reference.to_str().ok_or("expected a JSON reference row")?;
    let rows = sweep(program, reference, quality)?;
    let mut out = std::io::stdout().lock();
    use std::io::Write;
    for row in rows {
        writeln!(out, "{row}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() -> Result<(), String> {
    Err("the video helper requires a native host".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn reference_row(input: &str) -> Result<serde_json::Value, serde_json::Error> {
    use serde::de::{Deserializer, Error, MapAccess, Visitor};
    use serde_json::{Map, Value};

    // Parsing directly into Value would silently keep only the last copy
    // of a repeated field. Point validation would then see a different job.
    struct Reference;
    impl<'de> Visitor<'de> for Reference {
        type Value = Value;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("one measured VT reference object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut row = Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if row.contains_key(&key) {
                    return Err(A::Error::custom("duplicate VT reference field"));
                }
                row.insert(key, map.next_value()?);
            }
            Ok(Value::Object(row))
        }
    }

    let mut parser = serde_json::Deserializer::from_str(input);
    let row = parser.deserialize_map(Reference)?;
    parser.end()?;
    Ok(row)
}

#[cfg(not(target_arch = "wasm32"))]
fn sweep(program: &str, reference: &str, quality: Option<&str>) -> Result<Vec<String>, String> {
    use effectcraft_helper_host::video::vt::Point;
    use serde_json::{Value, json};

    let mut row = reference_row(reference).map_err(|e| e.to_string())?;
    if ["bitrate_kbps", "max_frame_qp", "vt_quality_permille", "quality_first"].iter().any(|&k| row.get(k).is_some()) {
        return Err("provide one reference row without encoder targets".into());
    }
    let [num, den]: [u32; 2] = serde_json::from_value(row["rate"].clone()).map_err(|_| "expected rate [num, den]")?;
    let count = |key: &str| row[key].as_u64().filter(|n| *n > 0).map(u128::from).ok_or_else(|| format!("expected positive {key}"));
    let frames = count("frames")?;
    let bytes = count("match_video_bytes")?;
    if num == 0 || den == 0 {
        return Err("expected positive frame rate".into());
    }

    let table = |row: &Value| -> Result<String, String> {
        let point: Point = serde_json::from_value(row.clone()).map_err(|e| e.to_string())?;
        point.argument()?;
        let table = json!({"program":program, "points":[row]});
        Ok(format!("vt-rate-v1={table}"))
    };

    if let Some(list) = quality {
        // Never infer Quality from the measured size. Keep each candidate
        // isolated so the host cannot select a different point on refusal.
        let mut seen = std::collections::BTreeSet::new();
        row["bitrate_kbps"] = json!(0);
        row["quality_first"] = json!(true);
        return list
            .split(',')
            .map(|value| {
                let q = value.parse::<u16>().map_err(|_| "expected comma-separated VT quality points")?;
                if !seen.insert(q) {
                    return Err("duplicate VT quality point".into());
                }
                row["vt_quality_permille"] = json!(q);
                table(&row)
            })
            .collect();
    }

    // Exact kbps is bytes * num / (125 * frames * den). Round inward at
    // the endpoints so a valid point cannot exceed either hard limit.
    let base = bytes * u128::from(num);
    let unit = frames * 125 * u128::from(den);
    let peak = u32::try_from(count("max_kbps")?).map_err(|_| "peak exceeds u32")?;
    // Match the host's rolling peak before generating any QP rows. Reserve
    // one byte per picture. Even a partial last group shares a full window
    // with earlier pictures, so only the excess can be spent again.
    let window = frames.min(u128::from(num.div_ceil(den)));
    let excess = (u128::from(peak) * 125).checked_sub(window).ok_or("peak cannot fit one byte per picture")?;
    let capacity = frames + frames.div_ceil(window) * excess;
    let ceiling = capacity.min(bytes * 3 / 2).min(u128::from(u64::MAX));
    if ceiling < bytes.max(frames) {
        return Err("no software match fits the one-second peak and frame count".into());
    }
    // Intersect the nominal range with averages whose ±5% interval
    // reaches the available payload. Keep fractional cadence exact.
    let scale = u128::from(num) * 20;
    let min = base.div_ceil(unit).max((frames * scale).div_ceil(21 * unit));
    let max = (base * 3 / (2 * unit)).min(ceiling * scale / (19 * unit)).min(u128::from(peak)).min(u128::from(i32::MAX as u32 / 1000));
    if min > max {
        return Err("no whole kbps lies inside the software byte window".into());
    }
    let mut rates = Vec::new();
    for percent in [100_u128, 110, 120, 125, 135, 150] {
        let rounded = (base * percent + 50 * unit) / (100 * unit);
        rates.push(u32::try_from(rounded.clamp(min, max)).map_err(|_| "bitrate exceeds u32")?);
    }
    rates.dedup();
    // The endpoints guarantee overlap with the reference and peak, but a
    // short, high-fps trial's ±5% window can fall between consecutive bytes.
    // Discard only that rate before crossing with QP. Other validation errors
    // still reject the input rather than silently changing the experiment.
    rates.retain(|&kbps| {
        let target = u128::from(kbps) * unit;
        (target * 19).div_ceil(scale) <= target * 21 / scale
    });
    if rates.is_empty() {
        return Err("no sampled average admits a whole-byte VT payload".into());
    }

    // Keep peak, source, GOP and project intent fixed. One table per trial
    // avoids duplicate rows with the same lookup key. Validate before printing.
    let mut tables = Vec::new();
    for qp in [30, 26, 22, 18] {
        row["max_frame_qp"] = json!(qp);
        for &kbps in &rates {
            row["bitrate_kbps"] = json!(kbps);
            tables.push(table(&row)?);
        }
    }
    Ok(tables)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use effectcraft_helper_host::video::vt::Calibration;
    use serde_json::{Value, json};

    #[test]
    fn scaled_references_keep_their_own_intent_even_at_the_same_average() -> Result<(), String> {
        for (codec, profile, depth, width, height, rate, frames, bytes) in [
            ("h264", "high", 8, 1280, 720, [24, 1], 24, 1_500_000),
            ("hevc", "main", 8, 1920, 1080, [30000, 1001], 30, 1_501_500),
            ("hevc", "main10", 10, 3840, 2160, [60000, 1001], 60, 1_501_500),
        ] {
            let mut reference = json!({
                "codec":codec, "profile":profile, "bit_depth":depth, "width":width, "height":height,
                "rate":rate, "frames":frames, "keyint":frames, "fallback_kbps":12000,
                "match_video_bytes":bytes, "max_kbps":12012
            });
            if codec == "hevc" {
                reference["project_quality"] = json!(70);
            }
            let mut seen = std::collections::BTreeSet::new();
            for arg in sweep("helper", &reference.to_string(), None)? {
                let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
                let mut table: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
                let row = table["points"][0].as_object_mut().ok_or("missing row")?;
                let kbps = row.remove("bitrate_kbps").and_then(|v| v.as_u64()).ok_or("missing average")?;
                let qp = row.remove("max_frame_qp").and_then(|v| v.as_u64()).ok_or("missing ceiling")?;
                assert!(seen.insert((kbps, qp)));
                assert_eq!(table["points"][0], reference);
            }
            assert!(seen.iter().any(|&(kbps, _)| kbps == 12000));
            for field in [r#""codec":"hevc""#, r#""bit_depth":8"#, r#""width":64"#, r#""rate":[1,1]"#] {
                let ambiguous = reference.to_string().replacen('{', &format!("{{{field},"), 1);
                assert!(sweep("helper", &ambiguous, None).is_err());
                assert!(sweep("helper", &ambiguous, Some("825")).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn an_empty_byte_interval_cannot_cancel_other_rates_or_equal_rate_qp_trials() -> Result<(), String> {
        // Synthetic arithmetic boundary. At 1000 fps a one-frame target of
        // 76 kbps is 9.5 bytes, so neither 9 nor 10 meets the ±5% guard.
        let reference = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[1000,1], "frames":1, "keyint":1, "fallback_kbps":56, "project_quality":70,
            "match_video_bytes":7, "max_kbps":100
        });
        let mut ceilings = std::collections::BTreeSet::new();
        let mut equal = std::collections::BTreeSet::new();
        for arg in sweep("helper", &reference.to_string(), None)? {
            let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
            let table: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let row = &table["points"][0];
            let kbps = row["bitrate_kbps"].as_u64().ok_or("missing average")?;
            let qp = row["max_frame_qp"].as_u64().ok_or("missing ceiling")?;
            assert!((7_u64..=10).any(|bytes| (bytes * 8).abs_diff(kbps) * 20 <= kbps));
            ceilings.insert(qp);
            if kbps == 56 {
                assert!(equal.insert(qp));
            }
        }
        assert!(ceilings.len() > 1);
        assert_eq!(equal, ceilings);
        Ok(())
    }

    #[test]
    fn fractional_peak_keeps_feasible_qp_trials_when_the_top_rate_cannot_fit() -> Result<(), String> {
        let mut row = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[15,2], "frames":16, "keyint":60, "fallback_kbps":15000,
            "match_video_bytes":160000, "max_kbps":800
        });
        let mut rates = std::collections::BTreeSet::new();
        for arg in sweep("helper", &row.to_string(), None)? {
            let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
            let table: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let point = &table["points"][0];
            assert_eq!(point["max_kbps"], row["max_kbps"]);
            rates.insert(point["bitrate_kbps"].as_u64().ok_or("missing average")?);
        }
        // Two eight-picture windows. The highest candidate's 95% floor
        // must fit, while the next whole kbps would need another byte.
        let fits = |kbps: u64| kbps * 125 * 16 * 2 * 19 <= 200_000 * 15 * 20;
        let top = *rates.last().ok_or("no surviving rate")?;
        assert!(rates.len() > 1 && fits(top) && !fits(top + 1));
        row["max_kbps"] = json!(639);
        assert!(sweep("helper", &row.to_string(), None).is_err());
        Ok(())
    }

    #[test]
    fn quality_candidates_keep_the_reference_and_never_mix_rate_modes() -> Result<(), String> {
        let mut row = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[30000,1001], "frames":60, "keyint":60, "fallback_kbps":15000,
            "project_quality":70, "match_video_bytes":3_003_001, "max_kbps":54000
        });
        let args = sweep("helper", &row.to_string(), Some("795,825"))?;
        assert_eq!(args.len(), 2);
        for (arg, q) in args.iter().zip([795, 825]) {
            let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
            let table: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let mut exact = row.clone();
            exact["bitrate_kbps"] = json!(0);
            exact["quality_first"] = json!(true);
            exact["vt_quality_permille"] = json!(q);
            assert_eq!(table["points"], json!([exact]));
        }
        for invalid in ["", "0", "700,1001", "825,825", "700,"] {
            assert!(sweep("helper", &row.to_string(), Some(invalid)).is_err());
        }
        for (key, value) in [("width", json!(3839)), ("bit_depth", json!(8)), ("alpha", json!(true)), ("max_frame_qp", json!(28))] {
            let mut bad = row.clone();
            bad[key] = value;
            assert!(sweep("helper", &bad.to_string(), Some("825")).is_err(), "{key}");
        }
        row.as_object_mut().ok_or("expected object")?.remove("match_video_bytes");
        assert!(sweep("helper", &row.to_string(), Some("825")).is_err());
        Ok(())
    }

    #[test]
    fn short_fractional_reference_preserves_keys_and_rounds_inward() -> Result<(), String> {
        let mut row = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[30000,1001], "frames":60, "keyint":60, "fallback_kbps":15000,
            "project_quality":70, "match_video_bytes":3_003_001, "max_kbps":54000
        });
        let mut rates = std::collections::BTreeSet::new();
        for arg in sweep("helper", &row.to_string(), None)? {
            let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
            let table: Calibration = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let [point] = table.points.as_slice() else { return Err("ambiguous table".into()) };
            assert_eq!(point.project_quality, Some(70));
            assert_eq!(point.fallback_kbps, 15000);
            let value: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let p = &value["points"][0];
            assert!(rates.insert((p["max_frame_qp"].as_u64(), p["bitrate_kbps"].as_u64().ok_or("missing average")?)));
        }
        assert!(rates.iter().any(|&(_, n)| n == 12001));
        assert!(rates.iter().any(|&(_, n)| n == 18000));
        assert!(rates.iter().all(|&(_, n)| (12001..=18000).contains(&n)));
        row["max_kbps"] = json!(13000);
        let limited = sweep("helper", &row.to_string(), None)?;
        assert!(!limited.is_empty() && limited.len() < rates.len());
        for arg in limited {
            let raw = arg.strip_prefix("vt-rate-v1=").ok_or("missing selector")?;
            let table: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            assert!((12001..=13000).contains(&table["points"][0]["bitrate_kbps"].as_u64().ok_or("missing average")?));
        }
        row["max_kbps"] = json!(12000);
        assert!(sweep("helper", &row.to_string(), None).is_err());
        row["max_kbps"] = json!(54000);
        row["match_video_bytes"] = json!(1);
        assert!(sweep("helper", &row.to_string(), None).is_err());
        Ok(())
    }
}
