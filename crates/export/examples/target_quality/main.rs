//! Offline SDR delivery experiment. See docs/tessera/target-quality.md.
//! Inputs, installed executables, model files and staging parent must be trusted.

mod sample;
mod stream;
mod tools;

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use effectcraft_export::shot::quality::{Measurement, Probe, Recipe, Scores, Target, search};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Clip {
    width: usize,
    height: usize,
    depth: usize,
    fps: usize,
    shots: Vec<Range<usize>>,
    reference: PathBuf,
    model: String,
    target: Target,
    stream: bool,
}

impl Clip {
    fn parse(args: &[String], stream: bool) -> Result<Self> {
        let [models, width, height, depth, fps, ends, mean, tail, reference] = args else {
            return Err("expected MODEL_DIR WIDTH HEIGHT DEPTH FPS SHOT_ENDS MEAN TAIL REFERENCE.yuv".into());
        };
        let (width, height, depth, fps) = (width.parse()?, height.parse()?, depth.parse()?, fps.parse()?);
        let file = match (width, height) {
            (1920, 1080) => "vmaf_v1.0.16_3d0h.json",
            (3840, 2160) => "vmaf_v1.0.16_1d5h_2160.json",
            _ => return Err("requires native 1920x1080 or 3840x2160 SDR".into()),
        };
        if !matches!(depth, 8 | 10) || !matches!(fps, 24 | 25 | 30) {
            return Err("requires planar 8/10-bit SDR 4:2:0 at 24, 25 or 30 fps".into());
        }
        let model = Path::new(models).canonicalize()?.join(file);
        let model = model.to_str().filter(|s| !s.contains([':', '='])).ok_or("unsupported model path")?.to_owned();
        if !Path::new(&model).is_file() {
            return Err(format!("missing v1 model {model}").into());
        }
        let mut shots = Vec::new();
        let mut start = 0;
        for end in ends.split(',') {
            let end: usize = end.parse()?;
            if end <= start || end > 1_000_000 || shots.len() >= 128 {
                return Err("expected increasing exclusive shot ends, up to 128 shots and one million pictures".into());
            }
            shots.push(start..end);
            start = end;
        }
        let target = Target::new(mean.parse()?, tail.parse()?).ok_or("require 0 <= tail <= mean <= 100")?;
        Ok(Self { width, height, depth, fps, shots, reference: Path::new(reference).canonicalize()?, model, target, stream })
    }

    fn frames(&self) -> usize {
        self.shots.last().map_or(0, |shot| shot.end)
    }

    fn frame_bytes(&self) -> usize {
        self.width * self.height * 3 / 2 * self.depth.div_ceil(8)
    }

    fn pool(&self, mut frames: Vec<f64>, label: &str) -> Result<(Scores, Vec<Scores>)> {
        let mut scores = Vec::with_capacity(self.shots.len());
        for shot in &self.shots {
            let score = Scores::pool(&mut frames[shot.clone()]).ok_or("missing shot scores")?;
            println!("{label} shot={shot:?} {score:?}");
            scores.push(score);
        }
        let movie = Scores::pool(&mut frames).ok_or("missing movie scores")?;
        let meets = self.target.meets(movie) && scores.iter().all(|&s| self.target.meets(s));
        println!("{label} full {movie:?} meets_floors={meets}");
        Ok((movie, scores))
    }

    fn compare(&self, cpu: &str, vt: &str) -> Result<()> {
        let dir = tempfile::tempdir()?;
        self.validate(&self.reference, self.frames())?;
        let cpu = Path::new(cpu).canonicalize()?;
        let vt = Path::new(vt).canonicalize()?;
        if cpu == vt || cpu == self.reference || vt == self.reference {
            return Err("expected distinct reference, CPU and VT files".into());
        }
        let evaluate = |label, decoded: &Path| {
            let frames = self.score(&self.reference, decoded, self.frames(), dir.path())?;
            self.pool(frames, label)
        };
        let (base, cpu_shots) = evaluate("CPU", &cpu)?;
        let (candidate, vt_shots) = evaluate("VT", &vt)?;
        for ((span, a), b) in self.shots.iter().zip(cpu_shots).zip(vt_shots) {
            println!("VT-CPU shot={span:?} mean={:+.4} worst_five={:+.4}", b.mean - a.mean, b.worst_five - a.worst_five);
        }
        println!("VT-CPU full mean={:+.4} worst_five={:+.4}", candidate.mean - base.mean, candidate.worst_five - base.worst_five);
        println!("Measurement only. Provider, timing and frame alignment require separate evidence.");
        Ok(())
    }

    fn probe(&self, samples: &[sample::Window], recipe: Recipe, root: &Path, budget: &impl Fn() -> Result<()>) -> Result<Probe> {
        let mut measured = Vec::with_capacity(samples.len());
        let mut encode = Duration::ZERO;
        let mut bytes = 0;
        for sample in samples {
            budget()?;
            let dir = tempfile::tempdir_in(root)?;
            let trial = self.run(&sample.raw, sample.frames, recipe, dir.path())?;
            let mut frames = trial.frames;
            let scores = Scores::pool(&mut frames).ok_or("missing sample scores")?;
            println!("probe {recipe:?} start={} frames={} {scores:?}", sample.start, sample.frames);
            measured.push((sample.start, scores));
            encode += trial.encode;
            bytes += trial.bytes;
            if !self.target.meets(scores) && measured.len() < samples.len() {
                println!("rejected {recipe:?} after {}/{} samples encode_us={}", measured.len(), samples.len(), encode.as_micros());
                return Ok(Probe::FailedShot(scores));
            }
        }
        measured.sort_unstable_by_key(|&(start, _)| start);
        let shots = measured.into_iter().map(|(_, scores)| scores).collect();
        println!("probe {recipe:?} encode_us={} bytes={bytes}", encode.as_micros());
        Ok(Probe::Complete(Measurement { shots, encode, bytes }))
    }

    fn tune(&self, baseline: Duration, destination: &Path) -> Result<()> {
        if baseline.is_zero() || destination.try_exists()? || destination.extension().is_none_or(|e| e != "mp4") {
            return Err("need a positive baseline and an unused .mp4 destination".into());
        }
        let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
        let start = Instant::now();
        let dir = tempfile::tempdir_in(parent)?;
        self.validate(&self.reference, self.frames())?;
        let samples = self.windows(dir.path())?;
        // Even a zero-time full encode cannot save more than the baseline.
        // Reject as soon as the search alone makes the cost gate impossible.
        let budget = || -> Result<()> {
            if start.elapsed().as_nanos() * 100 >= baseline.as_nanos() * 15 {
                return Err("search exhausted 15% of baseline before full verification".into());
            }
            Ok(())
        };
        let pick = search(self.target, self.shots.len(), |recipe| self.probe(&samples, recipe, dir.path(), &budget))?;
        budget()?;
        let search_time = start.elapsed();
        println!("sample winner {:?} search_us={}", pick.recipe, search_time.as_micros());
        let trial = self.run(&self.reference, self.frames(), pick.recipe, dir.path())?;
        let (movie, shots) = self.pool(trial.frames, "winner")?;
        let full = Measurement { shots, encode: trial.encode, bytes: trial.bytes };
        let elapsed = start.elapsed();
        println!(
            "full encode_us={} bytes={} through_verification_us={} baseline_us={}",
            full.encode.as_micros(),
            full.bytes,
            elapsed.as_micros(),
            baseline.as_micros()
        );
        pick.verify(self.target, movie, &full, baseline, search_time, elapsed)?;
        fs::hard_link(dir.path().join("encoded.mp4"), destination)?;
        println!("Published silent AV1 sample-search result {:?} total_us={}", pick.recipe, start.elapsed().as_micros());
        Ok(())
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, options @ .., first, second] = args.as_slice() else {
        return Err("see docs/tessera/target-quality.md for tune and compare syntax".into());
    };
    let clip = Clip::parse(options, mode == "tune-stream")?;
    if clip.stream && !cfg!(unix) {
        return Err("tune-stream requires Unix with /dev/stdin".into());
    }
    println!("mode={mode} model={} depth={} fps={} target={:?}", clip.model, clip.depth, clip.fps, clip.target);
    match mode.as_str() {
        "compare" => clip.compare(first, second),
        "tune" | "tune-stream" => clip.tune(Duration::from_micros(first.parse()?), Path::new(second)),
        _ => Err("expected compare, tune or tune-stream".into()),
    }
}
