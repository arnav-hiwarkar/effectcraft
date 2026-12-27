//! Offline VideoToolbox versus CPU measurements. See docs/vt-rate.md.
//! Never select a runtime provider or change the existing BD gate.
mod input;

use std::collections::BTreeSet;
use std::io::{self, BufRead};
use std::path::Path;
use std::process::ExitCode;

use input::{Backend, Movie, Session};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Clip<'a> {
    scene: &'a str,
    codec: &'a str,
    frames: u32,
    fps: &'a str,
    reference: &'a str,
}

impl Clip<'_> {
    fn geometry(&self) -> (u32, u32) {
        if self.scene.ends_with("4k") { (3840, 2160) } else { (1920, 1080) }
    }
}

#[derive(Clone, Copy, Debug)]
struct Scores {
    mean: f64,
    tail: f64,
}

fn summarize(values: &[f64]) -> (Scores, Vec<usize>) {
    let mut order: Vec<_> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    order.truncate(values.len().div_ceil(20));
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let tail = order.iter().map(|&i| values[i]).sum::<f64>() / order.len() as f64;
    (Scores { mean, tail }, order)
}

fn report(route: &str, movie: &Movie) -> Scores {
    let (scores, worst) = summarize(&movie.scores);
    println!("{route} bytes={} mean={:.6} worst5_mean={:.6} worst5_indices={worst:?}", movie.payload, scores.mean, scores.tail);
    for i in worst {
        println!("{route} worst5 frame={i} score={:.6}", movie.scores[i]);
    }
    scores
}

fn eligible(cpu: Scores, vt: Scores, cpu_bytes: u64, vt_bytes: u64, target: f64) -> bool {
    let matched = u128::from(cpu_bytes.abs_diff(vt_bytes)) * 20 <= u128::from(cpu_bytes);
    matched && vt.mean >= cpu.mean.max(target) && vt.tail >= cpu.tail.max(target)
}

struct Trial {
    recipe: String,
    micros: u64,
    scores: Scores,
}

impl Trial {
    fn confirmed(&self, full: &Trial, cpu_us: u64, search_us: u64) -> bool {
        self.recipe == full.recipe
            && (self.scores.mean - full.scores.mean).abs() <= 1.5
            && (self.scores.tail - full.scores.tail).abs() <= 1.5
            && full.micros < cpu_us
            && u128::from(search_us) * 100 <= u128::from(cpu_us - full.micros) * 15
    }
}

struct Prediction {
    key: String,
    frames: u32,
    trial: Trial,
    // The sample trials are serial. Even before scoring, their total is a
    // lower bound on the end-to-end search cost the producer must supply.
    trial_us: u64,
}

// Whole-export pair keys include duration and controls. Use the host's
// separate device tag for the ladder and keep it in the winning recipe.
fn check_recipes(codec: &str, trials: &[&str], prior: Option<&Trial>) -> Result<()> {
    let prefix = match codec {
        "h264" => "vtcal1:h264:high:8:",
        "hevc" => "vtcal1:hevc:main:8:",
        _ => return Err("unsupported VT calibration format".into()),
    };
    let mut device = None;
    let mut recipes = BTreeSet::new();
    for recipe in trials.iter().step_by(3) {
        let (tag, name) = recipe.split_once('/').ok_or("expected calibration_device/recipe")?;
        if !tag.strip_prefix(prefix).is_some_and(|id| super::digest(id, 16)) || device.replace(tag).is_some_and(|first| first != tag) {
            return Err("missing, mixed or wrong-format VT calibration device".into());
        }
        if name.trim().is_empty() || !recipes.insert(name) || prior.is_some_and(|trial| trial.recipe != *recipe) {
            return Err("empty, repeated or changed VT recipe or calibration device".into());
        }
    }
    Ok(())
}

struct Screen<'a> {
    backend: Backend,
    models: &'a Path,
    target: Option<f64>,
    // A sample row and its full validation must be adjacent and name the same case.
    selected: Option<Prediction>,
}

impl Screen<'_> {
    fn row(&mut self, line: &str) -> Result<bool> {
        // A malformed intervening row must also consume the prediction.
        let prediction = self.selected.take();
        let fields: Vec<_> = line.split('\t').collect();
        let &[stage, scene, codec, case, fps, frames, kind, reference, cpu_path, cpu_us, search_us, "verified-vt", ref trials @ ..] = fields.as_slice() else {
            return Err("expected a paired row with verified VT receipt".into());
        };
        println!("stage={stage} scene={scene} codec={codec} case={case} reference={kind}");
        if !super::SCENES.contains(&scene) && scene != "title4k" {
            return Err("unsupported scene or format (alpha, 10-bit and odd are outside this screen)".into());
        }
        if !matches!(codec, "h264" | "hevc") || !super::digest(case, 64) || !matches!(kind, "original" | "proxy") {
            return Err("expected h264/hevc, case SHA-256 and original or proxy I420".into());
        }
        let key = format!("{scene}/{codec}/{case}/{fps}");
        let clip = Clip { scene, codec, fps, frames: frames.parse()?, reference };
        match (stage, self.target, &prediction) {
            ("retro", None, None) if trials.len() == 3 && !trials[0].trim().is_empty() && cpu_us == "-" && search_us == "-" => {}
            ("sample", Some(_), None) if trials.len() >= 6 && trials.len().is_multiple_of(3) && cpu_us == "-" && search_us == "-" => {
                check_recipes(codec, trials, None)?;
            }
            ("full", Some(_), Some(prior)) if key == prior.key && clip.frames > prior.frames && trials.len() == 3 => {
                check_recipes(codec, trials, Some(&prior.trial))?;
            }
            _ => return Err("expected a retro pair or a sample ladder followed by its matching full pair".into()),
        }
        let session = Session::new(self.models, &clip, self.backend)?;
        let cpu = session.score(&clip, Path::new(cpu_path))?;
        let baseline = report("cpu", &cpu);
        let mut files = BTreeSet::from([Path::new(cpu_path).canonicalize()?]);
        let mut best: Option<Trial> = None;
        let mut trial_us = 0_u64;
        for point in trials.chunks_exact(3) {
            let [recipe, micros, path] = point else { return Err("incomplete VT trial".into()) };
            if !files.insert(Path::new(path).canonicalize()?) {
                return Err("reused movie".into());
            }
            let micros = if stage == "retro" && *micros == "-" { 0 } else { super::positive(micros)? };
            trial_us = trial_us.checked_add(micros).ok_or("trial time overflow")?;
            let vt = session.score(&clip, Path::new(path))?;
            let scores = report(&format!("vt/{recipe}"), &vt);
            let deltas: Vec<_> = vt.scores.iter().zip(&cpu.scores).map(|(v, c)| v - c).collect();
            let (delta, worst) = summarize(&deltas);
            println!(
                "VT-CPU mean={:+.6} worst5_mean_change={:+.6} worst5_aligned_delta={:+.6} worst5_delta_indices={worst:?} payload_ratio={:.6}",
                delta.mean,
                scores.tail - baseline.tail,
                delta.tail,
                vt.payload as f64 / cpu.payload as f64
            );
            let matched = eligible(baseline, scores, cpu.payload, vt.payload, self.target.unwrap_or_default());
            if kind == "original" && matched && best.as_ref().is_none_or(|b| micros < b.micros) {
                best = Some(Trial { recipe: (*recipe).into(), micros, scores });
            }
        }
        if kind == "proxy" {
            eprintln!("HOLD proxy-only comparison, no original-reference quality verdict");
            return Ok(false);
        }
        let Some(best) = best else {
            eprintln!("HOLD no VT point meets the payload, mean and worst-5% screen");
            return Ok(false);
        };
        match stage {
            "sample" => {
                println!("sample choice={} sample_us={} pending full verification", best.recipe, best.micros);
                self.selected = Some(Prediction { key, frames: clip.frames, trial: best, trial_us });
            }
            "full" => {
                let prior = prediction.ok_or("missing sample prediction")?;
                let cpu_us = super::positive(cpu_us)?;
                let search_us = super::positive(search_us)?;
                if search_us < prior.trial_us || !prior.trial.confirmed(&best, cpu_us, search_us) {
                    eprintln!("HOLD mismatched recipe, prediction miss, no saving or invalid search budget");
                    return Ok(false);
                }
                let speed = cpu_us as f64 / (best.micros as f64 + search_us as f64);
                println!("confirmed recipe={} supplied whole-export ratio including search={speed:.4}x", best.recipe);
            }
            _ => println!("retro quality screen only, speed unverified"),
        }
        Ok(true)
    }
}

fn run(args: &[String]) -> Result<bool> {
    let (backend, args) = match args {
        [flag, rest @ ..] if flag == "--filter" => (Backend::Filter, rest),
        [flag, rest @ ..] if flag == "--parity" => (Backend::Parity, rest),
        _ => (Backend::Staged, args),
    };
    let [models, head, manifest, mode] = args else {
        return Err("usage: software-bd --vt-v1 [--filter|--parity] MODEL_DIR HEAD MANIFEST_SHA256 retro|93|95 < pairs.tsv".into());
    };
    if !super::digest(head, 40) || !super::digest(manifest, 64) {
        return Err("expected full application SHA and evidence manifest SHA-256".into());
    }
    let target = match mode.as_str() {
        "retro" => None,
        "93" => Some(93.0),
        "95" => Some(95.0),
        _ => return Err("expected retro, 93 or 95".into()),
    };
    println!("VT vs CPU head={head} manifest={manifest} mode={mode} backend={backend:?}");
    let mut screen = Screen { backend, models: Path::new(models), target, selected: None };
    let mut complete = true;
    let mut count = 0;
    for line in io::stdin().lock().lines() {
        count += 1;
        match screen.row(&line?) {
            Ok(ok) => complete &= ok,
            Err(e) => {
                eprintln!("HOLD row {count}: {e}");
                complete = false;
            }
        }
    }
    if screen.selected.is_some() {
        eprintln!("HOLD missing full-file confirmation");
        complete = false;
    }
    Ok(complete && count > 0)
}

pub(super) fn main(args: &[String]) -> ExitCode {
    match run(args) {
        Ok(true) => {
            println!("PASS supplied VMAF v1 comparisons only, no corpus or release verdict");
            ExitCode::SUCCESS
        }
        result => {
            if let Err(e) = result {
                eprintln!("{e}");
            }
            eprintln!("HOLD incomplete or unmatched VT evidence");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prediction_cannot_cross_encoders_or_formats_even_with_the_same_recipe_name() {
        let first = "vtcal1:hevc:main:8:0123456789abcdef/q820";
        let second = "vtcal1:hevc:main:8:0123456789abcdef/q830";
        let changed = "vtcal1:hevc:main:8:0123456789abcdee/q820";
        let trial = Trial { recipe: first.into(), micros: 100, scores: Scores { mean: 99.0, tail: 98.0 } };
        assert!(check_recipes("hevc", &[first, "100", "a", second, "110", "b"], None).is_ok());
        assert!(check_recipes("hevc", &[second, "110", "b", changed, "100", "a"], None).is_err());
        assert!(check_recipes("hevc", &[first, "120", "full"], Some(&trial)).is_ok());
        assert!(check_recipes("hevc", &[changed, "120", "full"], Some(&trial)).is_err());
        assert!(check_recipes("h264", &[first, "120", "full"], None).is_err());
        for bad in ["q820", "videotoolbox:0/q820", "vtcal1:hevc:main:8:dead/q820", "vtcal1:hevc:main10:10:0123456789abcdef/q820"] {
            assert!(check_recipes("hevc", &[bad, "100", "a"], None).is_err());
        }
    }

    #[test]
    fn one_bad_frame_vetoes_an_improved_average_and_a_matched_payload() {
        let (cpu, _) = summarize(&[95.0; 21]);
        let mut values = [99.0; 21];
        values[18] = 40.0;
        let (vt, indices) = summarize(&values);
        assert_eq!(indices, [18, 0]);
        assert!(vt.mean > cpu.mean && vt.tail < cpu.tail);
        assert!(!eligible(cpu, vt, 1000, 1000, 93.0));
        assert!(eligible(cpu, cpu, 1000, 1050, 95.0));
        assert!(!eligible(cpu, cpu, 1000, 104, 95.0));
        assert_eq!(summarize(&[98.0, 51.0]).0.tail, 51.0);
    }

    #[test]
    fn a_sample_win_needs_the_same_recipe_full_tail_and_affordable_search() {
        let trial = |id: &str, tail| Trial { recipe: id.to_owned(), micros: 100, scores: Scores { mean: 99.0, tail } };
        let sample = trial("q820", 98.0);
        assert!(sample.confirmed(&trial("q820", 97.0), 1100, 150));
        assert!(!sample.confirmed(&trial("q820", 96.0), 1100, 100));
        assert!(!sample.confirmed(&trial("q830", 98.0), 1100, 100));
        assert!(!sample.confirmed(&trial("q820", 98.0), 1100, 151));
        assert!(!sample.confirmed(&trial("q820", 98.0), 99, 1));
    }
}
