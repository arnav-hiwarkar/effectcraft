//! Offline comparison of independently verified exports. See docs/tessera/software-bd.md.
//! No encoder execution, default selection or permission to publish.

mod curve;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead};
use std::process::ExitCode;

use curve::Point;

const SCENES: [&str; 10] = ["demo", "title", "cards", "moving", "footage", "heavy", "cards4k", "moving4k", "footage4k", "short"];
const REFUSALS: [&str; 3] = ["alpha", "10-bit", "odd"];
const EPS: f64 = 1e-10;

struct Run<'a> {
    helper: &'a str,
    baseline: &'a str,
    head: &'a str,
    manifest: &'a str,
}

fn digest(s: &str, length: usize) -> bool {
    s.len() == length && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl<'a> Run<'a> {
    fn parse(args: &'a [String]) -> Result<Self, &'static str> {
        let [helper, head, manifest] = args else {
            return Err("usage: software-bd aom-av1|aom-av1-rt10|aom-av1-good6|kvazaar HEAD MANIFEST_SHA256 < results.tsv");
        };
        let baseline = match helper.as_str() {
            "aom-av1" | "aom-av1-rt10" | "aom-av1-good6" => "craft-av1",
            "kvazaar" => "craft-hevc",
            _ => return Err("unknown software encoder recipe"),
        };
        if !digest(head, 40) || !digest(manifest, 64) {
            return Err("need a full commit and paired experiment manifest SHA-256");
        }
        Ok(Self { helper, baseline, head, manifest })
    }
}

#[derive(Default)]
struct Scene {
    case: String,
    base: Vec<Point>,
    candidate: Vec<Point>,
}

impl Scene {
    fn compare(&self, plane: usize, av1: bool) -> Result<curve::Delta, &'static str> {
        if av1 && self.base.iter().map(|p| p.kbps).ne(self.candidate.iter().map(|p| p.kbps)) {
            return Err("unpaired AV1 bitrate targets");
        }
        let delta = curve::compare(&self.base, &self.candidate, plane)?;
        if av1 {
            // Four clustered knots can cover a tiny tail of the delivery range.
            // compare already checked both curves have at least four points.
            for ladder in [&self.base, &self.candidate] {
                let span = ladder[ladder.len() - 1].quality[plane] - ladder[0].quality[plane];
                if delta.high - delta.low < span * 0.5 {
                    return Err("less than half the AV1 quality range overlaps");
                }
            }
        }
        Ok(delta)
    }
}

struct Corpus {
    av1: bool,
    scenes: BTreeMap<String, Scene>,
    refused: BTreeMap<String, String>,
}

fn positive(s: &str) -> Result<u64, &'static str> {
    s.parse().ok().filter(|&n| n > 0).ok_or("expected a positive integer")
}

impl Corpus {
    fn new(run: &Run<'_>) -> Self {
        Self { av1: run.baseline == "craft-av1", scenes: BTreeMap::new(), refused: BTreeMap::new() }
    }

    fn add(&mut self, run: &Run<'_>, row: &str) -> Result<(), &'static str> {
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
        let [target, bytes, y, u, v, a, b, c, d, e] = rest else {
            return Err("expected kbps, video bytes, three PSNRs and five whole-export times");
        };
        let kbps = target.parse::<u32>().ok().filter(|n| (50..=100_000).contains(n)).ok_or("invalid target")?;
        let db = |s: &str| s.parse::<f64>().map_err(|_| "invalid PSNR");
        let mut times = [positive(a)?, positive(b)?, positive(c)?, positive(d)?, positive(e)?];
        times.sort_unstable();
        ladder.push(Point { kbps, bytes: positive(bytes)?, quality: [db(y)?, db(u)?, db(v)?], micros: times[2] });
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Hold,
    Kill,
}

fn evaluate(mut corpus: Corpus) -> Verdict {
    let mut kill = false;
    let mut complete = true;
    let mut cases = BTreeSet::new();
    let mut rate_sum = [0.0; 3];
    let mut speed_sum = [0.0; 3];
    let mut worst_rate = [f64::NEG_INFINITY; 3];
    let mut worst_speed = [f64::INFINITY; 3];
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
        pair.base.sort_unstable_by_key(|p| p.kbps);
        pair.candidate.sort_unstable_by_key(|p| p.kbps);
        for (i, plane) in ["Y", "U", "V"].into_iter().enumerate() {
            let delta = match pair.compare(i, corpus.av1) {
                Ok(delta) => delta,
                Err(why) => {
                    eprintln!("HOLD {scene} {plane} {why}");
                    complete = false;
                    continue;
                }
            };
            let curve::Delta { low, high, log_rate, log_speed } = delta;
            let dominated = log_rate > EPS && log_speed < -EPS;
            kill |= dominated;
            let label = if dominated { "KILL" } else { "measured" };
            println!("{scene} {plane} {low:.3}..{high:.3} dB BD-rate {:+.3}% speed {:.3}x {label}", log_rate.exp_m1() * 100.0, log_speed.exp());
            rate_sum[i] += log_rate;
            speed_sum[i] += log_speed;
            worst_rate[i] = worst_rate[i].max(log_rate);
            worst_speed[i] = worst_speed[i].min(log_speed);
        }
    }
    let mut pass = complete;
    if complete {
        let n = SCENES.len() as f64;
        for (i, plane) in ["Y", "U", "V"].into_iter().enumerate() {
            let speed = (speed_sum[i] / n).exp();
            println!(
                "corpus {plane} geometric mean BD-rate {:+.3}% speed {speed:.3}x worst BD-rate {:+.3}% slowest {:.3}x",
                (rate_sum[i] / n).exp_m1() * 100.0,
                worst_rate[i].exp_m1() * 100.0,
                worst_speed[i].exp(),
            );
            pass &= worst_rate[i] <= EPS && worst_speed[i] >= -EPS && speed >= 3.0 - EPS;
        }
    }
    if kill {
        Verdict::Kill
    } else if pass {
        Verdict::Pass
    } else {
        Verdict::Hold
    }
}

fn report() -> Result<Verdict, String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let run = Run::parse(&args)?;
    let mut corpus = Corpus::new(&run);
    for (i, line) in io::stdin().lock().lines().enumerate() {
        corpus.add(&run, &line.map_err(|e| e.to_string())?).map_err(|why| format!("row {} {why}", i + 1))?;
    }
    println!("{} vs {} head {} manifest {}", run.helper, run.baseline, run.head, run.manifest);
    Ok(evaluate(corpus))
}

fn main() -> ExitCode {
    match report() {
        Ok(Verdict::Pass) => {
            println!("PASS numerical gate only");
            ExitCode::SUCCESS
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
