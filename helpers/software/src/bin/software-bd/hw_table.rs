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
const PLANES: [&str; 3] = ["Y", "U", "V"];
// The same limits the host applies to an installed table.
const MAX_RATE_PCT: f64 = 2.0;
const MIN_SPEED: f64 = 1.5;
const MAX_RANGES: usize = 256;
// The host accepts every value between the tested ends, so no gap may be wide.
const MAX_RATE_STEP: u64 = 2;
const MAX_LENGTH_STEP: u64 = 4;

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

// Everything the host puts in one range key, at every tested length.
struct Group {
    class: (String, u64, u64),
    lengths: BTreeMap<u64, BTreeMap<String, Scene>>,
}

struct Evidence<'a> {
    request: Request<'a>,
    groups: BTreeMap<u64, Group>,
    decoded: BTreeSet<String>,
}

fn range_key(s: &str) -> Result<u64, &'static str> {
    if !digest(s, 16) {
        return Err("expected the 16 digit range_key printed by hardware_export --probe");
    }
    u64::from_str_radix(s, 16).map_err(|_| "invalid range key")
}

/// What one length proved over its complete scene list.
struct Fit {
    eligible: BTreeSet<u32>,
    points: usize,
    worst: [f64; 3],
    speed: f64,
}

impl Fit {
    fn new(label: &str, required: &[&str], scenes: &mut BTreeMap<String, Scene>, cases: &mut BTreeSet<String>) -> Result<Self, String> {
        let mut fit = Self { eligible: BTreeSet::new(), points: usize::MAX, worst: [f64::NEG_INFINITY; 3], speed: f64::INFINITY };
        for (i, &scene) in required.iter().enumerate() {
            let pair = scenes.get_mut(scene).ok_or_else(|| format!("{label}: {scene} missing"))?;
            if !cases.insert(pair.case.clone()) {
                return Err(format!("{label}: {scene} repeats another case"));
            }
            pair.base.sort_unstable_by_key(|p| p.target);
            pair.candidate.sort_unstable_by_key(|p| p.target);
            if i == 0 {
                fit.eligible = pair.candidate.iter().map(|p| p.target).collect();
            }
            for (plane, name) in PLANES.into_iter().enumerate() {
                let why = |reason: &str| format!("{label}: {scene} {name} {reason}");
                let delta = pair.compare(plane, true).map_err(why)?;
                // The host accepts any bitrate in the range, so an average
                // gain must not hide a loss. The peak also bounds the mean.
                let peak = delta.rate.peak_log.exp_m1() * 100.0;
                if peak > MAX_RATE_PCT {
                    return Err(why(&format!("needs up to {peak:+.3}% more bytes at equal quality")));
                }
                let time = delta.time.ok_or_else(|| why("has no timings"))?;
                let floor = (-time.peak_log).exp();
                if floor < MIN_SPEED {
                    return Err(why(&format!("falls to {floor:.3}x software speed at equal quality")));
                }
                let inside: BTreeSet<u32> = pair.candidate.iter().filter(|p| (delta.low..=delta.high).contains(&p.quality[plane])).map(|p| p.target).collect();
                fit.points = fit.points.min(inside.len());
                fit.eligible.retain(|target| inside.contains(target));
                fit.worst[plane] = fit.worst[plane].max(delta.rate.mean_log.exp_m1() * 100.0);
                fit.speed = fit.speed.min(floor);
            }
        }
        Ok(fit)
    }
}

// Both ends of the tested values, when no neighbours are too far apart.
fn ends(values: impl IntoIterator<Item = u64>, step: u64) -> Option<[u64; 2]> {
    let mut values = values.into_iter();
    let first = values.next()?;
    let mut last = first;
    for value in values {
        if value > last.saturating_mul(step) {
            return None;
        }
        last = value;
    }
    Some([first, last])
}

impl Group {
    fn range(&mut self, key: u64, cases: &mut BTreeSet<String>) -> Result<String, String> {
        let (codec, width, height) = &self.class;
        let label = format!("{codec} {width}x{height} {key:016x}");
        let required: &[&str] = if (*width, *height) == (3840, 2160) { &UHD } else { &HD };
        let tested: BTreeSet<u32> = self.lengths.values().flat_map(BTreeMap::values).flat_map(|pair| &pair.candidate).map(|p| p.target).collect();
        let mut eligible = tested.clone();
        let mut points = usize::MAX;
        let mut worst = [f64::NEG_INFINITY; 3];
        let mut speed = f64::INFINITY;
        for (frames, scenes) in &mut self.lengths {
            let fit = Fit::new(&format!("{label} {frames} frames"), required, scenes, cases)?;
            eligible.retain(|target| fit.eligible.contains(target));
            points = points.min(fit.points);
            speed = speed.min(fit.speed);
            for (all, one) in worst.iter_mut().zip(fit.worst) {
                *all = all.max(one);
            }
        }
        let (Some(&low), Some(&high)) = (eligible.first(), eligible.last()) else {
            return Err(format!("{label}: no bitrate lies inside every compared quality range"));
        };
        if tested.range(low..=high).ne(&eligible) {
            return Err(format!("{label}: a bitrate between {low} and {high} kbps was not compared at every length"));
        }
        let kbps =
            ends(eligible.iter().map(|&n| n.into()), MAX_RATE_STEP).ok_or_else(|| format!("{label}: tested bitrates are more than {MAX_RATE_STEP}x apart"))?;
        // Two ends alone say nothing about a length between them.
        if self.lengths.len() == 2 {
            return Err(format!("{label}: also test a length between the two ends"));
        }
        let frames =
            ends(self.lengths.keys().copied(), MAX_LENGTH_STEP).ok_or_else(|| format!("{label}: tested lengths are more than {MAX_LENGTH_STEP}x apart"))?;
        let [y, u, v] = worst;
        eprintln!("{label} {kbps:?} kbps {frames:?} frames admitted, worst BD-rate Y {y:+.3}% U {u:+.3}% V {v:+.3}%, slowest {speed:.3}x");
        let ([k0, k1], [f0, f1]) = (kbps, frames);
        let quality = format!(
            r#"{{"key":"{key:016x}","points":{points},"worst_scene_bd_pct_yuv":[{y:.6},{u:.6},{v:.6}],"median_speed_vs_patched_sw":{speed:.6},"independent_decode_and_metadata_passed":true}}"#
        );
        Ok(format!(r#"{{"kbps":[{k0},{k1}],"frames":[{f0},{f1}],"quality":{quality}}}"#))
    }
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
        let hardware = match route {
            "patched-software" => false,
            "hardware" => true,
            _ => return Err("expected patched-software or hardware"),
        };
        if !self.decoded.insert(decoded.into()) {
            return Err("decoded pictures reused for another row");
        }
        let class = (codec.to_owned(), positive(width)?, positive(height)?);
        let group = self.groups.entry(range_key(key)?).or_insert_with(|| Group { class: class.clone(), lengths: BTreeMap::new() });
        if group.class != class {
            return Err("one range key used for two codecs or frame sizes");
        }
        let scenes = group.lengths.entry(positive(frames)?).or_default();
        let pair = scenes.entry(scene.into()).or_insert_with(|| Scene { case: case.into(), source: Some(source.clone()), ..Scene::default() });
        if pair.case != case || pair.source.as_ref() != Some(&source) {
            return Err("different source or settings for the same scene");
        }
        let point = Point { target, bytes: positive(bytes)?, micros: Some(median(times)?), quality: score(&source, decoded)? };
        let ladder = if hardware { &mut pair.candidate } else { &mut pair.base };
        ladder.push(point);
        Ok(())
    }

    fn table(mut self) -> Result<String, String> {
        if !(1..=MAX_RANGES).contains(&self.groups.len()) {
            return Err(format!("expected 1 to {MAX_RANGES} range keys, found {}", self.groups.len()));
        }
        let mut cases = BTreeSet::new();
        let ranges = self.groups.iter_mut().map(|(&key, group)| group.range(key, &mut cases)).collect::<Result<Vec<_>, _>>()?;
        let Request { api, generation, render_node, .. } = self.request;
        let node = render_node.map(|n| format!(r#""render_node":{n},"#)).unwrap_or_default();
        Ok(format!(r#"[{{"api":"{api}","generation":"{generation}",{node}"ranges":[{}]}}]"#, ranges.join(",")))
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let mut evidence = Evidence::new(Request::parse(args)?);
    for (i, line) in io::stdin().lock().lines().enumerate() {
        evidence.add(&line.map_err(|e| e.to_string())?, measure::planes).map_err(|why| format!("row {} {why}", i + 1))?;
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
    const KEY: &str = "0123456789abcdef";

    // The decoded path carries the scores, so an edit changes a picture's
    // quality the same way it changes any other field.
    fn table(lengths: &[u32], edit: impl Fn(&str, bool, u32, &mut Vec<String>)) -> Result<String, String> {
        let args = ["qsv".into(), "driver-1".into(), "a".repeat(40), "b".repeat(64), "128".into()];
        let mut evidence = Evidence::new(Request::parse(&args)?);
        for &frames in lengths {
            for (i, scene) in HD.into_iter().enumerate() {
                for level in 0..LEVELS {
                    for hardware in [false, true] {
                        let q = 30 + level;
                        let (route, bytes, us) = if hardware { ("hardware", 1900 << level, "100") } else { ("patched-software", 2000 << level, "400") };
                        let case = format!("{:064x}", frames as usize * 100 + i);
                        let mut row = vec![args[2].clone(), args[3].clone(), "hevc-main".into(), scene.into(), case, route.into(), "verified".into()];
                        row.extend([1000 << level, bytes, 1920, 1080, frames].map(|n: u32| n.to_string()));
                        row.extend(["original".into(), format!("{scene}.yuv"), format!("{q}/{q}/{q}/{scene}/{route}/{frames}"), KEY.into()]);
                        row.extend([us; 5].map(String::from));
                        edit(scene, hardware, level, &mut row);
                        evidence.add(&row.join("\t"), |_, decoded| Ok(decoded.split('/').take(3).map(|s| s.parse().unwrap()).collect()))?;
                    }
                }
            }
        }
        evidence.table()
    }

    #[test]
    fn one_weak_scene_or_plane_refuses_the_range() {
        let whole = table(&[180], |_, _, _, _| {}).unwrap();
        assert!(whole.contains(r#""kbps":[1000,16000],"frames":[180,180]"#), "{whole}");

        let chroma = table(&[180], |scene, hardware, level, row| {
            if scene == "footage" && hardware {
                let q = 30 + level;
                row[14] = format!("{q}/{q}/{}.5/{scene}/hw", q - 1);
            }
        });
        assert!(chroma.unwrap_err().contains("footage V"));
        let slow = table(&[180], |scene, hardware, _, row| {
            if scene == "heavy" && hardware {
                row[16..].fill("300".into());
            }
        });
        assert!(slow.unwrap_err().contains("heavy"));
    }

    #[test]
    fn a_rate_outside_the_compared_quality_ends_the_range() {
        // Software never reached the best hardware picture in one scene.
        let clipped = table(&[180], |scene, hardware, level, row| {
            if scene == "cards" && hardware {
                let q = 31 + level;
                row[14] = format!("{q}/{q}/{q}/{scene}/hw");
            }
        });
        assert!(clipped.unwrap().contains(r#""kbps":[1000,8000]"#));
        // Same curves, but too far apart to speak for the bitrates between.
        let sparse = table(&[180], |_, _, level, row| row[7] = (100 << (2 * level)).to_string());
        assert!(sparse.unwrap_err().contains("bitrates"));
    }

    #[test]
    fn a_length_range_needs_a_passing_length_between_its_ends() {
        let range = table(&[60, 240, 900], |_, _, _, _| {}).unwrap();
        assert!(range.contains(r#""frames":[60,900]"#), "{range}");
        assert!(table(&[60, 240], |_, _, _, _| {}).unwrap_err().contains("between"));
        assert!(table(&[60, 100, 900], |_, _, _, _| {}).unwrap_err().contains("lengths"));
        let middle = table(&[60, 240, 900], |scene, hardware, _, row| {
            if scene == "title" && hardware && row[11] == "240" {
                row[16..].fill("300".into());
            }
        });
        assert!(middle.unwrap_err().contains("240 frames: title"));
        // One length skipped a bitrate that the others tested.
        let gap = table(&[60, 240, 900], |_, _, level, row| {
            if row[11] == "240" && level == 2 {
                row[7] = "3000".into();
            }
        });
        assert!(gap.is_err());
    }

    #[test]
    fn archived_style_evidence_cannot_be_admitted() {
        let field = |index: usize, value: &'static str| {
            table(&[180], move |scene, hardware, level, row| {
                if scene == "title" && hardware && level == 2 {
                    row[index] = value.into();
                }
            })
        };
        assert!(field(12, "proxy").is_err());
        assert!(field(6, "fallback").is_err());
        assert!(field(15, "00000000000000ff").is_err());
        assert!(field(2, "hevc-main10").is_err());
        let stock = table(&[180], |_, hardware, _, row| {
            if !hardware {
                row[5] = "stock-software".into();
            }
        });
        assert!(stock.is_err());
        // One delivered rate per scene is a point, not a curve.
        let args = ["VideoToolbox".into(), "mac".into(), "a".repeat(40), "b".repeat(64)];
        let mut single = Evidence::new(Request::parse(&args).unwrap());
        for (i, scene) in HD.into_iter().enumerate() {
            for route in ["patched-software", "hardware"] {
                let row = format!(
                    "{}\t{}\th264-high\t{scene}\t{i:064x}\t{route}\tverified\t15000\t9000\t1920\t1080\t180\toriginal\tr\t{scene}/{route}\t{KEY}\t1\t1\t1\t1\t1",
                    args[2], args[3]
                );
                single.add(&row, |_, _| Ok(vec![50.0; 3])).unwrap();
            }
        }
        assert!(single.table().is_err());
    }
}
