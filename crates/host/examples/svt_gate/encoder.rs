//! A single raw-source screen, separate from the cold whole-export SVT gate.
use super::{Result, Value, compare, curve, hash, positive, report};

fn ladder(input: &Value, name: &str, backend: &str) -> Result<Vec<super::Point>> {
    let rows = &input[name];
    let points = curve(rows, backend, hash(&input["source"])?)?;
    let rates = input["rates"].as_array().ok_or("missing sweep plan")?;
    if rates.len() != points.len() || points.iter().zip(rates).any(|(point, kbps)| kbps.as_u64() != Some(u64::from(point.target))) {
        return Err("incomplete or altered rate plan");
    }
    for row in rows.as_array().ok_or("missing rows")? {
        hash(&row["file_sha256"])?;
    }
    Ok(points)
}

fn direct(input: &Value, recipe: &str, frames: u64, fps: u64) -> Result<()> {
    let pins = &input["pins"];
    hash(&pins["driver"])?;
    hash(&pins["helper"])?;
    let cuts = input["cuts"].as_array().ok_or("missing shot plan")?;
    if cuts.len() >= 1024 {
        return Err("too many shots");
    }
    let mut start = 0;
    for cut in cuts {
        let end = positive(cut)?;
        if end >= frames || !(2..=2 * fps).contains(&end.saturating_sub(start)) {
            return Err("invalid interior shot");
        }
        start = end;
    }
    if frames - start > 2 * fps {
        return Err("overlong final shot");
    }
    let mode = if recipe == "pipe-kvazaar" { "target-bitrate" } else { "cbr" };
    for row in input["candidate"].as_array().ok_or("missing direct rows")? {
        if row["prediction"] != "low-delay"
            || row["rate_mode"] != mode
            || row["cuts"] != input["cuts"]
            || row["helper"] != pins["helper"]
            || row["driver"] != pins["driver"]
            || row["reused"].as_u64() != Some(0)
        {
            return Err("wrong helper policy, pins, reuse or cut plan");
        }
    }
    Ok(())
}

pub(super) fn gate(input: &Value) -> Result<bool> {
    if input["status"] != "measured" {
        return Err("failed or smoke-only sweep");
    }
    let recipe = input["recipe"].as_str().ok_or("missing recipe")?;
    let (speed, rate): (f64, f64) = match recipe {
        "kvazaar" | "pipe-kvazaar" => (2., 1.05),
        "pipe-svt10" | "pipe-libaom" | "library-x265" | "library-svt8" | "library-svt10" | "library-svt12" | "x264" | "x265" | "libaom" | "libvpx"
        | "rav1e" | "svt8" | "svt10" | "svt12" | "openh264" => (1.5, 1.02),
        _ => return Err("unknown candidate"),
    };
    let pins = &input["pins"];
    if hash(&pins["stock"])?.eq_ignore_ascii_case(hash(&pins["patched"])?) {
        return Err("identical Craft builds");
    }
    for tool in ["ffmpeg", "ffprobe"] {
        hash(&pins[tool])?;
    }
    let regime = input["regime"].as_str().filter(|s| !s.is_empty()).ok_or("missing regime")?;
    let (w, h) = (positive(&input["width"])?, positive(&input["height"])?);
    let (frames, fps) = (positive(&input["frames"])?, positive(&input["fps"])?);
    if !w.is_multiple_of(2) || !h.is_multiple_of(2) || fps > 120 {
        return Err("expected even I420 and at most 120 fps");
    }
    let eligible = matches!(recipe, "pipe-svt10" | "pipe-libaom" | "pipe-kvazaar");
    if eligible {
        direct(input, recipe, frames, fps)?;
    } else {
        let policy = match recipe {
            "svt8" | "svt10" | "svt12" | "library-svt8" | "library-svt10" | "library-svt12" => "random access SVT VQ",
            "x265" | "library-x265" => "x265 ultrafast with library prediction defaults",
            "libaom" => "libaom good 6 with default lag",
            "kvazaar" => "libkvazaar fast GOP zero",
            _ => "library prediction settings",
        };
        println!("Diagnostic FFmpeg library control only ({policy}, FFmpeg bitrate target)");
    }
    println!("{recipe} {regime} {w}x{h} {frames} frames at {fps} fps, encoder process screen only");
    let candidate = ladder(input, "candidate", recipe)?;
    let stock = ladder(input, "stock", "stock")?;
    let patched = ladder(input, "patched", "patched")?;
    report("vs stock", compare("stock", &stock, &candidate)?);
    let result = compare("patched", &patched, &candidate)?;
    report("vs patched", result);
    // The raw-plane ratios are still useful diagnostics on a container
    // that lacks colour metadata. Never qualify it for review.
    for name in ["stock", "patched", "candidate"] {
        for row in input[name].as_array().ok_or("missing rows")? {
            let tags = &row["colour"];
            if tags["color_range"] != "tv" || ["color_space", "color_transfer", "color_primaries"].iter().any(|&key| tags[key] != "bt709") {
                return Err("missing or changed limited BT.709 colour");
            }
        }
    }
    Ok(eligible && result[0] >= speed.ln() - 1e-12 && result[1..].iter().all(|&r| r <= rate.ln() + 1e-12))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sweep(recipe: &str, ns: u64, bytes: u64) -> Value {
        let source = "01".repeat(32);
        let rows = |backend: &str, elapsed: u64, size: u64| {
            (1..=6u64)
                .map(|i| {
                    json!({
                        "source":source, "backend":backend, "verified":true, "kbps":100*i, "video_bytes":size*i,
                        "wall_ns":vec![elapsed;5], "y":30+i,"u":31+i,"v":32+i, "file_sha256":"cd".repeat(32),
                        "colour":{"color_range":"tv","color_space":"bt709","color_transfer":"bt709","color_primaries":"bt709"}
                    })
                })
                .collect::<Vec<_>>()
        };
        json!({
            "source":source, "recipe":recipe, "status":"measured", "regime":"moving", "width":320, "height":180,
            "fps":30, "frames":90, "rates":[100,200,300,400,500,600],
            "pins":{"stock":"02".repeat(32),"patched":"03".repeat(32),"ffmpeg":"04".repeat(32),"ffprobe":"05".repeat(32)},
            "stock":rows("stock",400,1000), "patched":rows("patched",300,1000), "candidate":rows(recipe,ns,bytes)
        })
    }

    fn pipe(recipe: &str, ns: u64, bytes: u64) -> Value {
        let mut data = sweep(recipe, ns, bytes);
        data["pins"]["helper"] = json!("06".repeat(32));
        data["pins"]["driver"] = json!("07".repeat(32));
        data["cuts"] = json!([39]);
        for row in data["candidate"].as_array_mut().unwrap() {
            row["helper"] = json!("06".repeat(32));
            row["driver"] = json!("07".repeat(32));
            row["cuts"] = json!([39]);
            row["prediction"] = json!("low-delay");
            row["rate_mode"] = json!(if recipe == "pipe-kvazaar" { "target-bitrate" } else { "cbr" });
            row["reused"] = json!(0);
        }
        data
    }

    #[test]
    fn compares_to_patched_and_keeps_the_separate_hevc_budget() {
        assert_eq!(gate(&pipe("pipe-svt10", 200, 1020)), Ok(true));
        assert_eq!(gate(&pipe("pipe-svt10", 201, 1020)), Ok(false));
        assert_eq!(gate(&pipe("pipe-kvazaar", 150, 1050)), Ok(true));
        assert_eq!(gate(&pipe("pipe-kvazaar", 151, 1000)), Ok(false));
        assert_eq!(gate(&pipe("pipe-kvazaar", 150, 1051)), Ok(false));
        assert_eq!(gate(&sweep("openh264", 10, 500)), Ok(false));
    }

    #[test]
    fn a_wrapper_report_cannot_stand_in_for_a_pinned_direct_pipe() {
        for recipe in ["svt8", "svt10", "svt12", "library-svt10", "x265", "library-x265", "kvazaar", "libaom"] {
            assert_eq!(gate(&sweep(recipe, 1, 500)), Ok(false));
        }
        let mut data = pipe("pipe-kvazaar", 151, 1000);
        data["pins"]["driver"] = Value::Null;
        assert!(gate(&data).is_err());
        data["pins"]["driver"] = json!("07".repeat(32));
        data["frames"] = json!(100);
        assert!(gate(&data).is_err());
        data["frames"] = json!(90);
        assert_eq!(gate(&data), Ok(false));
        for (field, value) in [
            ("prediction", json!("random-access")),
            ("rate_mode", json!("cbr")),
            ("cuts", json!([40])),
            ("reused", json!(1)),
            ("helper", json!("00".repeat(32))),
        ] {
            let mut changed = data.clone();
            changed["candidate"][1][field] = value;
            assert!(gate(&changed).is_err());
        }
    }

    #[test]
    fn matching_luma_cannot_hide_chroma_loss_or_a_missing_control() {
        let mut data = pipe("pipe-libaom", 120, 1000);
        for point in data["candidate"].as_array_mut().unwrap() {
            point["u"] = json!(point["u"].as_f64().unwrap() - 0.5);
        }
        assert_eq!(gate(&data), Ok(false));
        data["stock"][2]["source"] = json!("ff".repeat(32));
        assert!(gate(&data).is_err());
        let mut data = sweep("x265", 120, 1000);
        data["candidate"][0]["colour"]["color_transfer"] = Value::Null;
        assert_eq!(gate(&data), Err("missing or changed limited BT.709 colour"));
        let mut data = sweep("x265", 120, 1000);
        data["rates"][2] = json!(301);
        assert!(gate(&data).is_err());
    }
}
