//! Turn raw paired measurements into one installed hardware table.
//! Plane errors are read from decoded pictures here. The operator supplies no
//! summary, and any gap refuses the whole table. See docs/tessera/hw-table.md.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead};
use std::process::ExitCode;

use super::curve::Point;
use super::measure::{self, Source};
use super::{Scene, digest, median, positive};

// The runtime key has no content identity, so it must hold for every kind of
// source. `short` has its own length and could only ever speak for itself.
const HD: [&str; 6] = ["demo", "title", "cards", "moving", "footage", "heavy"];
const UHD: [&str; 3] = ["cards4k", "moving4k", "footage4k"];
const APIS: [&str; 5] = ["VideoToolbox", "nvenc", "amf", "qsv", "vaapi"];
const METRICS: [&str; 4] = ["Y", "U", "V", "VMAF"];
// The same limits the host applies to an installed table.
const MAX_RATE_PCT: f64 = 2.0;
const MIN_SPEED: f64 = 1.5;
const QUALITY_ROUNDOFF: f64 = 1e-9;
const MAX_ROWS: usize = 256;

struct Request<'a> {
    api: &'static str,
    generation: &'a str,
    head: &'a str,
    manifest: &'a str,
    render_node: Option<u16>,
}

impl<'a> Request<'a> {
    fn parse(args: &'a [String]) -> Result<Self, &'static str> {
        let (api, generation, head, manifest, node) = match args {
            [api, generation, head, manifest] => (api, generation, head, manifest, None),
            [api, generation, head, manifest, node] => (api, generation, head, manifest, Some(node)),
            _ => return Err("usage: software-bd --hw-table API GENERATION HEAD MANIFEST_SHA256 [RENDER_NODE] < rows.tsv"),
        };
        let api = APIS.into_iter().find(|name| name == api).ok_or("expected VideoToolbox, nvenc, amf, qsv or vaapi")?;
        // Plain characters only, so the value needs no JSON escaping.
        if !(1..=128).contains(&generation.len()) || !generation.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:+-".contains(&b)) {
            return Err("expected a generation of 1 to 128 letters, digits or ._:+-");
        }
        if !digest(head, 40) || !digest(manifest, 64) {
            return Err("need a full commit and paired experiment manifest SHA-256");
        }
        let render_node = match node {
            None => None,
            Some(n) if matches!(api, "qsv" | "vaapi") => {
                Some(n.parse::<u16>().ok().filter(|n| (100..=999).contains(n)).ok_or("expected a render node number from 100 to 999")?)
            }
            Some(_) => return Err("only qsv and vaapi take a render node"),
        };
        Ok(Self { api, generation, head, manifest, render_node })
    }
}

// Codec, width, height and frame count. The runtime key pins all four.
type Class = (String, u64, u64, u64);

#[derive(Default)]
struct Group {
    scenes: BTreeMap<String, Scene>,
    keys: BTreeMap<u32, u64>,
    // Failing one scene excludes the target from installation. Keep it
    // in the fitted curve so removing a poor point cannot improve it.
    curve_only: BTreeSet<u32>,
}

struct Evidence<'a> {
    request: Request<'a>,
    groups: BTreeMap<Class, Group>,
    decoded: BTreeSet<String>,
}

fn calibration_key(s: &str) -> Result<u64, &'static str> {
    if !digest(s, 16) {
        return Err("expected the 16 digit calibration_key printed by hardware_export --probe");
    }
    u64::from_str_radix(s, 16).map_err(|_| "invalid calibration key")
}

impl<'a> Evidence<'a> {
    fn new(request: Request<'a>) -> Self {
        Self { request, groups: BTreeMap::new(), decoded: BTreeSet::new() }
    }

    fn add(&mut self, row: &str, score: impl FnOnce(&Source, &str) -> Result<Vec<f64>, &'static str>) -> Result<(), &'static str> {
        let fields: Vec<_> = row.split('\t').collect();
        let &[head, manifest, codec, scene, case, route, "verified", kbps, bytes, width, height, frames, "original", reference, decoded, key, ref times @ ..] =
            fields.as_slice()
        else {
            return Err("expected a verified row scored against the original pre-encode pictures");
        };
        if head != self.request.head || manifest != self.request.manifest || !digest(case, 64) {
            return Err("different build or experiment, or invalid case SHA-256");
        }
        if !matches!(codec, "h264-high" | "hevc-main") {
            return Err("expected h264-high or hevc-main, ten-bit needs a native-depth reference");
        }
        let source = Source::new(width, height, frames, reference)?;
        let allowed: &[&str] = if source.is_uhd() { &UHD } else { &HD };
        if !allowed.contains(&scene) {
            return Err("scene does not belong to this frame size");
        }
        let target = kbps.parse::<u32>().ok().filter(|n| (50..=100_000).contains(n)).ok_or("invalid target kbps")?;
        let key = match route {
            "patched-software" if key == "-" => None,
            "hardware" => Some(calibration_key(key)?),
            "vt-screened" if self.request.api == "VideoToolbox" => Some(calibration_key(key)?),
            _ => return Err("expected patched-software without a key, or hardware with one"),
        };
        if !self.decoded.insert(decoded.into()) {
            return Err("decoded pictures reused for another row");
        }
        let class = (codec.to_owned(), positive(width)?, positive(height)?, positive(frames)?);
        let group = self.groups.entry(class).or_default();
        if route == "hardware" && self.request.api == "VideoToolbox" {
            group.curve_only.insert(target);
        }
        if let Some(key) = key
            && *group.keys.entry(target).or_insert(key) != key
        {
            return Err("scenes at one target used different settings or devices");
        }
        let pair = group.scenes.entry(scene.into()).or_insert_with(|| Scene { case: case.into(), source: Some(source.clone()), ..Scene::default() });
        if pair.case != case || pair.source.as_ref() != Some(&source) {
            return Err("different source or settings for the same scene");
        }
        let point = Point { target, bytes: positive(bytes)?, micros: Some(median(times)?), quality: score(&source, decoded)? };
        let ladder = if key.is_some() { &mut pair.candidate } else { &mut pair.base };
        ladder.push(point);
        Ok(())
    }

    fn table(mut self) -> Result<String, String> {
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        for ((codec, width, height, frames), group) in &mut self.groups {
            let label = format!("{codec} {width}x{height} {frames} frames");
            let required: &[&str] = if (*width, *height) == (3840, 2160) { &UHD } else { &HD };
            let mut eligible: BTreeSet<u32> = group.keys.keys().copied().collect();
            eligible.retain(|target| !group.curve_only.contains(target));
            let mut cases = BTreeSet::new();
            let mut points = usize::MAX;
            let mut worst = [f64::NEG_INFINITY; METRICS.len()];
            let mut speed = f64::INFINITY;
            for &scene in required {
                let pair = group.scenes.get_mut(scene).ok_or_else(|| format!("{label}: {scene} missing"))?;
                if !cases.insert(pair.case.clone()) {
                    return Err(format!("{label}: {scene} repeats another case"));
                }
                pair.base.sort_unstable_by_key(|p| p.target);
                pair.candidate.sort_unstable_by_key(|p| p.target);
                for (plane, bd) in worst.iter_mut().enumerate() {
                    let why = |reason: &str| format!("{label}: {scene} {} {reason}", METRICS[plane]);
                    let delta = pair.compare(plane, true).map_err(why)?;
                    if self.request.api == "VideoToolbox" {
                        if delta.rate.mean_log > 0.0 {
                            return Err(why(&format!("BD-rate loss {:+.6}%", delta.rate.mean_log.exp_m1() * 100.0)));
                        }
                        let unit = if plane < 3 { "dB" } else { "points" };
                        let (loss, bytes) = super::curve::worst_quality_loss(&pair.base, &pair.candidate, plane).map_err(why)?;
                        if loss > QUALITY_ROUNDOFF {
                            return Err(why(&format!("loses {loss:.9} {unit} at equal payload near {bytes:.0} bytes")));
                        }
                        // Paired targets were checked by compare. A device can
                        // underspend and win at equal bytes yet lose at this key.
                        for (sw, vt) in pair.base.iter().zip(&pair.candidate) {
                            let loss_at_target = sw.quality[plane] - vt.quality[plane];
                            if loss_at_target > QUALITY_ROUNDOFF && eligible.remove(&vt.target) {
                                eprintln!(
                                    "{label}: {scene} {} excludes {} kbps, loses {loss_at_target:.9} {unit} at requested rate",
                                    METRICS[plane], vt.target
                                );
                            }
                        }
                    }
                    // A key admits one exact bitrate, so an average gain must
                    // not hide a loss there. The peak also bounds the mean.
                    let peak = delta.rate.peak_log.exp_m1() * 100.0;
                    if peak > MAX_RATE_PCT {
                        return Err(why(&format!("needs up to {peak:+.3}% more bytes at equal quality")));
                    }
                    let time = delta.time.ok_or_else(|| why("has no timings"))?;
                    let floor = (-time.peak_log).exp();
                    if floor < MIN_SPEED {
                        return Err(why(&format!("falls to {floor:.3}x software speed at equal quality")));
                    }
                    let inside: BTreeSet<u32> =
                        pair.candidate.iter().filter(|p| (delta.low..=delta.high).contains(&p.quality[plane])).map(|p| p.target).collect();
                    points = points.min(inside.len());
                    eligible.retain(|target| inside.contains(target));
                    *bd = bd.max(delta.rate.mean_log.exp_m1() * 100.0);
                    speed = speed.min(floor);
                }
            }
            if eligible.is_empty() {
                return Err(format!("{label}: no bitrate passes every required screen and compared quality range"));
            }
            let [y, u, v, vmaf] = worst;
            for target in eligible {
                let key = group.keys[&target];
                if !seen.insert(key) {
                    return Err(format!("{label}: {target} kbps repeats another request's key"));
                }
                eprintln!("{label} {target} kbps admitted, worst BD-rate Y {y:+.3}% U {u:+.3}% V {v:+.3}% VMAF {vmaf:+.3}%, slowest {speed:.3}x");
                let family = if codec.as_str() == "h264-high" { "h264" } else { "hevc" };
                let workload = format!(r#"{{"codec":"{family}","bit_depth":8,"width":{width},"height":{height},"frames":{frames},"kbps":{target}}}"#);
                rows.push(format!(
                    r#"{{"key":"{key:016x}","workload":{workload},"points":{points},"worst_scene_bd_pct_yuv":[{y:.6},{u:.6},{v:.6}],"worst_scene_bd_pct_vmaf":{vmaf:.6},"median_speed_vs_patched_sw":{speed:.6},"independent_decode_and_metadata_passed":true}}"#
                ));
            }
        }
        if !(1..=MAX_ROWS).contains(&rows.len()) {
            return Err(format!("expected 1 to {MAX_ROWS} admitted requests, found {}", rows.len()));
        }
        let Request { api, generation, render_node, .. } = self.request;
        let node = render_node.map(|n| format!(r#""render_node":{n},"#)).unwrap_or_default();
        Ok(format!(r#"[{{"api":"{api}","generation":"{generation}",{node}"quality":[{}]}}]"#, rows.join(",")))
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let mut evidence = Evidence::new(Request::parse(args)?);
    let ffmpeg = std::env::var_os("EFFECTCRAFT_VMAF_FFMPEG")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_file())
        .ok_or("set EFFECTCRAFT_VMAF_FFMPEG to an absolute trusted FFmpeg executable with libvmaf")?;
    for (i, line) in io::stdin().lock().lines().enumerate() {
        evidence
            .add(&line.map_err(|e| e.to_string())?, |source, path| measure::hardware(source, path, &ffmpeg))
            .map_err(|why| format!("row {} {why}", i + 1))?;
    }
    evidence.table()
}

pub(super) fn main(args: &[String]) -> ExitCode {
    match run(args) {
        Ok(table) => {
            println!("{table}");
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("HOLD {why}\nNo table written.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: u32 = 5;

    fn key(level: u32) -> String {
        format!("{:016x}", 0xabc0 + level)
    }

    // The decoded path carries the scores, so an edit changes a picture's
    // quality the same way it changes any other field.
    fn table(edit: impl Fn(&str, bool, u32, &mut Vec<String>)) -> Result<String, String> {
        table_for("qsv", edit)
    }

    fn table_for(api: &str, edit: impl Fn(&str, bool, u32, &mut Vec<String>)) -> Result<String, String> {
        let mut args = vec![api.into(), "driver-1".into(), "a".repeat(40), "b".repeat(64)];
        if api == "qsv" {
            args.push("128".into());
        }
        let mut evidence = Evidence::new(Request::parse(&args)?);
        for (i, scene) in HD.into_iter().enumerate() {
            for level in 0..LEVELS {
                for hardware in [false, true] {
                    let q = 30 + level;
                    let (route, bytes, us) = if hardware { ("hardware", 1900 << level, "100") } else { ("patched-software", 2000 << level, "400") };
                    let mut row =
                        vec![args[2].clone(), args[3].clone(), "hevc-main".into(), scene.into(), format!("{i:064x}"), route.into(), "verified".into()];
                    row.extend([100 << level, bytes, 1920, 1080, 180].map(|n: u32| n.to_string()));
                    row.extend(["original".into(), format!("{scene}.yuv"), format!("{q}/{q}/{q}/{q}/{scene}/{route}")]);
                    row.push(if hardware { key(level) } else { "-".into() });
                    row.extend([us; 5].map(String::from));
                    edit(scene, hardware, level, &mut row);
                    evidence.add(&row.join("\t"), |_, decoded| Ok(decoded.split('/').take(4).map(|s| s.parse().unwrap()).collect()))?;
                }
            }
        }
        evidence.table()
    }

    #[test]
    fn vt_installs_only_the_same_target_screened_in_every_scene() {
        let intersect = table_for("VideoToolbox", |scene, hw, level, row| {
            if hw && (scene != "cards" || level != 2) {
                row[5] = "vt-screened".into();
            }
        })
        .unwrap();
        assert!(!intersect.contains(&key(2)));
        assert!((0..LEVELS).filter(|&n| n != 2).all(|n| intersect.contains(&key(n))));

        let disjoint = table_for("VideoToolbox", |scene, hw, level, row| {
            if hw && (scene == "cards") == (level == 2) {
                row[5] = "vt-screened".into();
            }
        });
        assert!(disjoint.is_err());
        assert!(table_for("VideoToolbox", |_, _, _, _| {}).is_err());
        assert!(
            table(|_, hw, _, row| {
                if hw {
                    row[5] = "vt-screened".into();
                }
            })
            .is_err()
        );
    }

    #[test]
    fn vt_rejects_local_chroma_loss_even_when_the_average_saves_bytes() {
        let run = |api| {
            table_for(api, |scene, hw, level, row| {
                if hw {
                    if api == "VideoToolbox" {
                        row[5] = "vt-screened".into();
                    }
                    if scene == "cards" && level == 2 {
                        row[8] = (2000 << level).to_string();
                        row[14] = "32/31.99/32/32/cards/hw".into();
                    }
                }
            })
        };
        assert!(run("qsv").is_ok());
        let reason = run("VideoToolbox").unwrap_err();
        assert!(reason.contains("cards U") && reason.contains("equal payload"), "{reason}");
    }

    #[test]
    fn vt_underspend_can_pass_both_curves_but_lose_chroma_at_requested_rate() {
        let output = table_for("VideoToolbox", |scene, hw, level, row| {
            if hw {
                row[5] = "vt-screened".into();
                if scene == "cards" && level == 2 {
                    // Five percent fewer bytes buys a favourable curve, but
                    // the user asking for 400 kbps still loses 0.01 dB on U.
                    row[14] = "32/31.99/32/32/cards/hw".into();
                }
            }
        })
        .unwrap();
        assert!(!output.contains(&key(2)));
        assert!((0..LEVELS).filter(|&n| n != 2).all(|n| output.contains(&key(n))));
    }

    #[test]
    fn vt_vmaf_loss_at_one_target_can_fail_the_key_or_the_entire_fit() {
        let run = |same_bytes| {
            table_for("VideoToolbox", |scene, hw, level, row| {
                if hw {
                    row[5] = "vt-screened".into();
                    if scene == "cards" && level == 2 {
                        row[14] = "32/32/32/31.99/cards/hw".into();
                        if same_bytes {
                            row[8] = (2000 << level).to_string();
                        }
                    }
                }
            })
        };
        // Underspending still wins at equal payload. Only this key loses.
        let output = run(false).unwrap();
        assert!(!output.contains(&key(2)));
        assert!((0..LEVELS).filter(|&n| n != 2).all(|n| output.contains(&key(n))));

        // Spending the full budget exposes the loss in the shared fit too.
        let reason = run(true).unwrap_err();
        assert!(reason.contains("cards VMAF") && reason.contains("equal payload"), "{reason}");
    }

    #[test]
    fn vt_needs_payload_overlap_and_no_average_rate_loss() {
        let run = |bytes: u32| {
            table_for("VideoToolbox", |_, hw, level, row| {
                if hw {
                    row[5] = "vt-screened".into();
                    row[8] = (bytes << level).to_string();
                }
            })
        };
        assert!(run(2000_u32).is_ok());
        assert!(run(2010).unwrap_err().contains("BD-rate"));
        assert!(run(400).unwrap_err().contains("payload overlap"));
    }

    #[test]
    fn one_weak_scene_or_plane_refuses_every_key() {
        let whole = table(|_, _, _, _| {}).unwrap();
        assert!((0..LEVELS).all(|level| whole.contains(&key(level))));
        for level in 0..LEVELS {
            let kbps = 100 << level;
            let request =
                format!(r#""key":"{}","workload":{{"codec":"hevc","bit_depth":8,"width":1920,"height":1080,"frames":180,"kbps":{kbps}}}"#, key(level));
            assert!(whole.contains(&request));
        }

        let chroma = table(|scene, hardware, level, row| {
            if scene == "footage" && hardware {
                let q = 30 + level;
                row[14] = format!("{q}/{q}/{}.5/{q}/{scene}/hw", q - 1);
            }
        });
        assert!(chroma.unwrap_err().contains("footage V"));
        let slow = table(|scene, hardware, _, row| {
            if scene == "heavy" && hardware {
                row[16..].fill("300".into());
            }
        });
        assert!(slow.unwrap_err().contains("heavy"));
    }

    #[test]
    fn plane_gains_do_not_mask_a_perceptual_regression() {
        let result = table(|scene, hardware, level, row| {
            if scene == "title" && hardware {
                let q = 30 + level;
                row[14] = format!("{q}/{q}/{q}/{}.5/{scene}/hw", q - 1);
            }
        });
        assert!(result.unwrap_err().contains("title VMAF"));
    }

    #[test]
    fn a_rate_outside_the_compared_quality_gets_no_key() {
        // Software never reached the best hardware picture in one scene.
        let clipped = table(|scene, hardware, level, row| {
            if scene == "cards" && hardware {
                let q = 31 + level;
                row[14] = format!("{q}/{q}/{q}/{q}/{scene}/hw");
            }
        })
        .unwrap();
        assert!(!clipped.contains(&key(LEVELS - 1)));
        assert!((0..LEVELS - 1).all(|level| clipped.contains(&key(level))));
    }

    #[test]
    fn archived_style_evidence_cannot_be_admitted() {
        let field = |index: usize, value: &'static str| {
            table(move |scene, hardware, level, row| {
                if scene == "title" && hardware && level == 2 {
                    row[index] = value.into();
                }
            })
        };
        assert!(field(12, "proxy").is_err());
        assert!(field(6, "fallback").is_err());
        assert!(field(15, "00000000000000ff").is_err());
        assert!(field(2, "hevc-main10").is_err());
        let stock = table(|_, hardware, _, row| {
            if !hardware {
                row[5] = "stock-software".into();
            }
        });
        assert!(stock.is_err());
        // One delivered rate per scene is a point, not a curve.
        let args = ["VideoToolbox".into(), "mac".into(), "a".repeat(40), "b".repeat(64)];
        let mut single = Evidence::new(Request::parse(&args).unwrap());
        for (i, scene) in HD.into_iter().enumerate() {
            for (route, key) in [("patched-software", "-"), ("hardware", "00000000000000aa")] {
                let row = format!(
                    "{}\t{}\th264-high\t{scene}\t{i:064x}\t{route}\tverified\t15000\t9000\t1920\t1080\t180\toriginal\tr\t{scene}/{route}\t{key}\t1\t1\t1\t1\t1",
                    args[2], args[3]
                );
                single.add(&row, |_, _| Ok(vec![50.0; METRICS.len()])).unwrap();
            }
        }
        assert!(single.table().is_err());
    }
}
