//! Offline comparison of independently verified exports. See docs/tessera/software-bd.md.
//! No encoder execution, default selection or permission to publish.

mod curve;
mod hw_table;
mod measure;
mod psnr_screen;
mod vt_v1;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead};
use std::process::ExitCode;

use curve::Point;

const SCENES: [&str; 10] = ["demo", "title", "cards", "moving", "footage", "heavy", "cards4k", "moving4k", "footage4k", "short"];
const REFUSALS: [&str; 3] = ["alpha", "10-bit", "odd"];
const EPS: f64 = 1e-10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Promotion,
    ScreenControl,
    Intra,
    Quality,
}

struct Run<'a> {
    mode: Mode,
    helper: &'a str,
    baseline: &'a str,
    head: &'a str,
    manifest: &'a str,
}

fn digest(s: &str, length: usize) -> bool {
    s.len() == length && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// The control is derived from the route. A faster preset cannot be
// substituted for the effect of changing the content hint.
fn screen_control(helper: &str) -> Option<&'static str> {
    match helper {
        "aom-av1-rt8-screen" => Some("aom-av1"),
        "aom-av1-rt10-screen" | "aom-av1-rt10-auto" => Some("aom-av1-rt10"),
        "aom-av1-good6-screen" => Some("aom-av1-good6"),
        _ => None,
    }
}

fn av1_recipe(name: &str) -> bool {
    matches!(name, "ffmpeg-aom-rt8" | "ffmpeg-shm-rt8" | "aom-av1" | "aom-av1-rt10" | "aom-av1-rt10-loop" | "aom-av1-good6") || screen_control(name).is_some()
}

impl<'a> Run<'a> {
    fn parse(args: &'a [String]) -> Result<Self, &'static str> {
        let (mode, baseline, helper, head, manifest) = match args {
            [helper, head, manifest] if helper == "kvazaar-holds" => (Mode::Intra, "craft-hevc-holds", helper, head, manifest),
            [helper, head, manifest] if helper == "kvazaar-intra" => (Mode::Intra, "craft-hevc-intra", helper, head, manifest),
            [helper, head, manifest] => {
                let baseline = match helper.as_str() {
                    name if av1_recipe(name) => "craft-av1",
                    "ffmpeg-x265" | "kvazaar" | "kvazaar-screen" | "kvazaar-screen-loop" => "craft-hevc",
                    _ => return Err("expected a supported software encoder recipe"),
                };
                (Mode::Promotion, baseline, helper, head, manifest)
            }
            [flag, helper, head, manifest] if flag == "--screen-control" => {
                let base = screen_control(helper).ok_or("expected a libaom screen or automatic tune recipe")?;
                (Mode::ScreenControl, base, helper, head, manifest)
            }
            [flag, baseline, helper, head, manifest] if flag == "--quality" => {
                if baseline == helper || [baseline, helper].iter().any(|s| s.is_empty() || s.contains(char::is_whitespace)) {
                    return Err("expected distinct nonempty route ids without whitespace");
                }
                (Mode::Quality, baseline.as_str(), helper, head, manifest)
            }
            _ => {
                return Err("usage: software-bd (RECIPE|--screen-control RECIPE|--quality BASE CANDIDATE) HEAD MANIFEST_SHA256 < results.tsv");
            }
        };
        if [baseline, helper.as_str()].contains(&"ffmpeg-x265-10") {
            return Err("Main10 requires a native-depth quality reference");
        }
        if (baseline == "craft-hevc-holds") != (helper == "kvazaar-holds") || baseline == "kvazaar-holds" || helper == "craft-hevc-holds" {
            return Err("expected craft-hevc-holds and kvazaar-holds for the fixed-QP comparison");
        }
        if !digest(head, 40) || !digest(manifest, 64) {
            return Err("need a full commit and paired experiment manifest SHA-256");
        }
        Ok(Self { mode, helper, baseline, head, manifest })
    }
}

#[derive(Clone, Default)]
struct Scene {
    case: String,
    source: Option<measure::Source>,
    base: Vec<Point>,
    candidate: Vec<Point>,
}

impl Scene {
    fn compare(&self, plane: usize, paired: bool) -> Result<curve::Delta, &'static str> {
        if paired && self.base.iter().map(|p| p.target).ne(self.candidate.iter().map(|p| p.target)) {
            return Err("unpaired sweep targets");
        }
        let delta = curve::compare(&self.base, &self.candidate, plane)?;
        if paired {
            // Four clustered knots can cover a tiny tail of the delivery range.
            // compare already checked both curves have at least four points.
            for ladder in [&self.base, &self.candidate] {
                let span = ladder[ladder.len() - 1].quality[plane] - ladder[0].quality[plane];
                if delta.high - delta.low < span * 0.5 {
                    return Err("less than half the quality range overlaps");
                }
            }
        }
        Ok(delta)
    }
}

#[derive(Clone, Default)]
struct Corpus {
    paired: bool,
    scenes: BTreeMap<String, Scene>,
    refused: BTreeMap<String, String>,
}

fn positive(s: &str) -> Result<u64, &'static str> {
    s.parse().ok().filter(|&n| n > 0).ok_or("expected a positive integer")
}

fn median(values: &[&str]) -> Result<u64, &'static str> {
    let [a, b, c, d, e] = values else { return Err("expected five whole-export times") };
    let mut times = [positive(a)?, positive(b)?, positive(c)?, positive(d)?, positive(e)?];
    times.sort_unstable();
    Ok(times[2])
}

impl Corpus {
    fn new(run: &Run<'_>) -> Self {
        // Quality-only runs name both routes explicitly. An AV1 recipe can
        // appear on either side, including a direct pipe versus shared test.
        let av1 = [run.baseline, run.helper].into_iter().any(|name| name == "craft-av1" || av1_recipe(name));
        let paired = av1
            || matches!(run.mode, Mode::Intra | Mode::ScreenControl)
            || run.baseline == "ffmpeg-x265"
            || matches!(run.helper, "ffmpeg-x265" | "kvazaar-holds" | "kvazaar-screen" | "kvazaar-screen-loop");
        Self { paired, ..Self::default() }
    }

    fn add(&mut self, run: &Run<'_>, row: &str) -> Result<(), &'static str> {
        self.add_with(run, row, measure::score)
    }

    fn add_with(&mut self, run: &Run<'_>, row: &str, score: impl FnOnce(&measure::Source, &str) -> Result<Vec<f64>, &'static str>) -> Result<(), &'static str> {
        let fields: Vec<_> = row.split('\t').collect();
        let &[head, manifest, scene, case, actual, status, ref rest @ ..] = fields.as_slice() else {
            return Err("incomplete record");
        };
        if head != run.head || manifest != run.manifest || !digest(case, 64) {
            return Err("different build or experiment, or invalid case SHA-256");
        }
        if REFUSALS.contains(&scene) {
            if actual != run.helper || status != "declined" || !rest.is_empty() || self.refused.contains_key(scene) {
                return Err("expected one explicit refusal per unsupported case");
            }
            self.refused.insert(scene.into(), case.into());
            return Ok(());
        }
        if !SCENES.contains(&scene) || status != "verified" {
            return Err("unknown scene or unverified export");
        }
        let pair = self.scenes.entry(scene.into()).or_insert_with(|| Scene { case: case.into(), ..Scene::default() });
        if pair.case != case {
            return Err("different source or settings for the same scene");
        }
        let ladder = if actual == run.baseline {
            &mut pair.base
        } else if actual == run.helper {
            &mut pair.candidate
        } else {
            return Err("wrong codec or encoder");
        };
        let [target, bytes, evidence @ ..] = rest else {
            return Err("expected sweep target and video bytes");
        };
        let (range, unit) = if run.helper == "kvazaar-holds" { (1..=100, "quality") } else { (50..=100_000, "kbps") };
        let target = target.parse::<u32>().ok().filter(|n| range.contains(n)).ok_or("invalid target")?;
        let bytes = positive(bytes)?;
        let (quality, micros) = match run.mode {
            Mode::Promotion | Mode::Intra => {
                let [y, u, v, times @ ..] = evidence else {
                    return Err("expected three PSNRs and five whole-export times");
                };
                let db = |s: &str| s.parse::<f64>().map_err(|_| "invalid PSNR");
                (vec![db(y)?, db(u)?, db(v)?], Some(median(times)?))
            }
            Mode::Quality | Mode::ScreenControl => {
                let [width, height, frames, reference, distorted, times @ ..] = evidence else {
                    return Err("expected width, height, frame count, reference and decoded I420 paths");
                };
                let micros = if run.mode == Mode::ScreenControl {
                    Some(median(times)?)
                } else if times.is_empty() {
                    None
                } else {
                    return Err("quality-only rows must omit timings");
                };
                let source = measure::Source::new(width, height, frames, reference)?;
                if scene.ends_with("4k") && !source.is_uhd() {
                    return Err("4k scene requires 3840x2160 frames");
                }
                if pair.source.as_ref().is_some_and(|old| old != &source) {
                    return Err("changed reference path, dimensions or frame count");
                }
                let scores = score(&source, distorted)?;
                println!("{scene} {actual} {target} {unit} {bytes} bytes Y U V VMAF SSIMULACRA2 {scores:?}");
                pair.source = Some(source);
                (scores, micros)
            }
        };
        ladder.push(Point { target, bytes, quality, micros });
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Hold,
    Kill,
    Regression,
    IntraPenalty,
    ScreenMiss,
    ScreenSignal,
}

fn evaluate(mut corpus: Corpus, mode: Mode) -> Verdict {
    let metrics = ["Y", "U", "V", "VMAF", "SSIMULACRA2"];
    let count = if matches!(mode, Mode::Quality | Mode::ScreenControl) { 5 } else { 3 };
    let mut graphics_wins = 0;
    let mut kill = false;
    let mut excessive_rate = false;
    let mut complete = true;
    let mut local_regression = false;
    let mut cases = BTreeSet::new();
    let mut rate_sum = [0.0; 5];
    let mut speed_sum = [0.0; 5];
    let mut worst_rate = [f64::NEG_INFINITY; 5];
    let mut worst_speed = [f64::INFINITY; 5];
    for control in REFUSALS {
        if let Some(case) = corpus.refused.get(control) {
            if !cases.insert(case.clone()) {
                eprintln!("HOLD {control} repeated case");
                complete = false;
            }
        } else {
            eprintln!("HOLD {control} missing refusal");
            complete = false;
        }
    }
    for scene in SCENES {
        let Some(pair) = corpus.scenes.get_mut(scene) else {
            eprintln!("HOLD {scene} missing");
            complete = false;
            continue;
        };
        if !cases.insert(pair.case.clone()) {
            eprintln!("HOLD {scene} repeated case");
            complete = false;
        }
        pair.base.sort_unstable_by_key(|p| p.target);
        pair.candidate.sort_unstable_by_key(|p| p.target);
        for (i, plane) in metrics[..count].iter().enumerate() {
            let delta = match pair.compare(i, corpus.paired) {
                Ok(delta) => delta,
                Err(why) => {
                    eprintln!("HOLD {scene} {plane} {why}");
                    complete = false;
                    continue;
                }
            };
            let curve::Delta { low, high, rate, time } = delta;
            let log_rate = rate.mean_log;
            let penalty = rate.peak_log.exp_m1() * 100.0;
            println!("{scene} {plane} peak fitted rate {penalty:+.6}% at quality {:.6}", rate.peak_quality);
            if rate.peak_log > EPS && log_rate <= EPS {
                eprintln!("HOLD {scene} {plane} local rate penalty despite nonpositive BD-rate, sample near {:.6}", rate.peak_quality);
                local_regression = true;
            }
            rate_sum[i] += log_rate;
            worst_rate[i] = worst_rate[i].max(log_rate);
            let rate = log_rate.exp_m1() * 100.0;
            if mode == Mode::Quality {
                let regressed = log_rate > EPS;
                kill |= regressed;
                let label = if regressed { "KILL" } else { "measured" };
                println!("{scene} {plane} {low:.3}..{high:.3} BD-rate {rate:+.6}% {label}");
            } else if let Some(time) = time {
                let speed = -time.mean_log;
                let floor = (-time.peak_log).exp();
                println!("{scene} {plane} minimum fitted speed {floor:.6}x at quality {:.6}", time.peak_quality);
                if time.peak_log > EPS && speed >= -EPS {
                    eprintln!("HOLD {scene} {plane} local slowdown despite mean speed, sample near quality {:.6}", time.peak_quality);
                    local_regression = true;
                }
                let graphics = matches!(scene, "title" | "cards");
                if mode == Mode::ScreenControl && *plane == "VMAF" && graphics && speed.exp() >= 1.3 - EPS {
                    graphics_wins += 1;
                }
                let dominated = log_rate > EPS && speed < -EPS;
                let excessive = mode == Mode::Intra && rate > 10.0 + EPS;
                excessive_rate |= excessive;
                kill |= dominated;
                let label = if dominated || excessive { "KILL" } else { "measured" };
                let unit = if i < 3 { " dB" } else { "" };
                println!("{scene} {plane} {low:.3}..{high:.3}{unit} BD-rate {rate:+.3}% speed {:.3}x {label}", speed.exp());
                speed_sum[i] += speed;
                worst_speed[i] = worst_speed[i].min(speed);
            } else {
                complete = false;
            }
        }
    }
    let mut pass = complete && !local_regression;
    if complete {
        let n = SCENES.len() as f64;
        for (i, plane) in metrics[..count].iter().enumerate() {
            let rate = (rate_sum[i] / n).exp_m1() * 100.0;
            let worst = worst_rate[i].exp_m1() * 100.0;
            if mode == Mode::Quality {
                println!("corpus {plane} geometric mean BD-rate {rate:+.6}% worst BD-rate {worst:+.6}%");
            } else {
                let speed = (speed_sum[i] / n).exp();
                println!("corpus {plane} geometric mean BD-rate {rate:+.3}% speed {speed:.3}x worst BD-rate {worst:+.3}% slowest {:.3}x", worst_speed[i].exp());
                pass &= worst_rate[i] <= EPS && worst_speed[i] >= -EPS && speed >= 3.0 - EPS;
            }
        }
    }
    if excessive_rate {
        return Verdict::IntraPenalty;
    }
    if kill && mode == Mode::Quality {
        return Verdict::Regression;
    }
    if kill {
        Verdict::Kill
    } else if mode == Mode::ScreenControl {
        // No promotion verdict from a comparison against another helper.
        if !complete {
            Verdict::Hold
        } else if graphics_wins != 2 {
            Verdict::ScreenMiss
        } else if !local_regression && worst_rate.iter().all(|&v| v <= EPS) && worst_speed.iter().all(|&v| v >= -EPS) {
            Verdict::ScreenSignal
        } else {
            Verdict::Hold
        }
    } else if pass {
        Verdict::Pass
    } else {
        Verdict::Hold
    }
}

fn report(args: &[String]) -> Result<Verdict, String> {
    let run = Run::parse(args)?;
    let mut corpus = Corpus::new(&run);
    for (i, line) in io::stdin().lock().lines().enumerate() {
        corpus.add(&run, &line.map_err(|e| e.to_string())?).map_err(|why| format!("row {} {why}", i + 1))?;
    }
    println!("{} vs {} head {} manifest {}", run.helper, run.baseline, run.head, run.manifest);
    Ok(evaluate(corpus, run.mode))
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [flag, rest @ ..] = args.as_slice()
        && flag == "--psnr-screen"
    {
        return psnr_screen::main(rest);
    }
    if let [flag, rest @ ..] = args.as_slice()
        && flag == "--vt-v1"
    {
        return vt_v1::main(rest);
    }
    if let [flag, rest @ ..] = args.as_slice()
        && flag == "--hw-table"
    {
        return hw_table::main(rest);
    }
    match report(&args) {
        Ok(Verdict::Pass) => {
            println!("PASS numerical gate only");
            ExitCode::SUCCESS
        }
        Ok(Verdict::ScreenMiss) => {
            eprintln!("KILL title and cards must each reach 1.3x at matched VMAF");
            ExitCode::from(2)
        }
        Ok(Verdict::ScreenSignal) => {
            println!("CONTROL title and cards met the matched VMAF target. Separate Craft AV1 comparison required.");
            ExitCode::SUCCESS
        }
        Ok(Verdict::IntraPenalty) => {
            eprintln!("KILL all-intra BD-rate penalty above 10% at equal quality");
            ExitCode::from(2)
        }
        Ok(Verdict::Regression) => {
            eprintln!("KILL positive BD-rate at equal quality");
            ExitCode::from(2)
        }
        Ok(Verdict::Kill) => {
            eprintln!("KILL slower and larger at equal quality");
            ExitCode::from(2)
        }
        result => {
            if let Err(why) = result {
                eprintln!("{why}");
            }
            eprintln!("HOLD incomplete evidence or outside the promotion budget");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
