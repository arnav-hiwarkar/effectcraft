use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Clip, Recipe, Result};

pub(super) struct Trial {
    pub frames: Vec<f64>,
    pub encode: Duration,
    pub bytes: u64,
}

fn execute(command: &mut Command) -> Result<()> {
    let status = command.stdin(Stdio::null()).status()?;
    if !status.success() {
        return Err(format!("{} exited with {status}", command.get_program().to_string_lossy()).into());
    }
    Ok(())
}

fn scores(csv: impl BufRead, frames: usize) -> Result<Vec<f64>> {
    let mut lines = csv.lines();
    let header = lines.next().ok_or("missing VMAF CSV")??;
    let fields: Vec<_> = header.split(',').map(str::trim).collect();
    if fields.first() != Some(&"Frame") || fields.iter().filter(|&&s| s == "quality_v1").count() != 1 {
        return Err("expected Frame and one explicitly named v1 score".into());
    }
    let column = fields.iter().position(|&s| s == "quality_v1").ok_or("missing v1 score")?;
    let mut values = Vec::with_capacity(frames);
    for i in 0..frames {
        let line = lines.next().ok_or("short VMAF log")??;
        let mut fields = line.split(',').map(str::trim);
        if fields.next().ok_or("missing frame")?.parse::<usize>()? != i {
            return Err("missing, repeated or out-of-order VMAF frame".into());
        }
        let value = fields.nth(column - 1).ok_or("missing score")?.parse::<f64>()?;
        if !(0.0..=100.0).contains(&value) {
            return Err("invalid v1 score".into());
        }
        values.push(value);
    }
    if lines.next().is_some() {
        return Err("extra VMAF frames".into());
    }
    Ok(values)
}

impl Clip {
    pub(super) fn validate(&self, path: &Path, frames: usize) -> Result<()> {
        let metadata = path.metadata()?;
        let size = frames as u64 * self.frame_bytes() as u64;
        if !metadata.is_file() || metadata.len() != size || path.extension().is_none_or(|ext| ext != "yuv") {
            return Err(format!("expected {size} bytes of planar .yuv input").into());
        }
        if self.depth == 10 {
            let mut file = File::open(path)?;
            let mut chunk = [0; 65536];
            let mut remaining = size;
            while remaining > 0 {
                let count = remaining.min(chunk.len() as u64) as usize;
                file.read_exact(&mut chunk[..count])?;
                if chunk[..count].chunks_exact(2).any(|v| v[1] > 3) {
                    return Err("expected low-aligned little-endian 10-bit codes".into());
                }
                remaining -= count as u64;
            }
        }
        Ok(())
    }

    pub(super) fn score(&self, reference: &Path, decoded: &Path, frames: usize, dir: &Path) -> Result<Vec<f64>> {
        self.validate(decoded, frames)?;
        let csv = dir.join("scores.csv");
        execute(
            Command::new("vmaf")
                .arg("--reference")
                .arg(reference)
                .arg("--distorted")
                .arg(decoded)
                .args(["--width", &self.width.to_string(), "--height", &self.height.to_string()])
                .args(["--pixel_format", "420", "--bitdepth", &self.depth.to_string()])
                .args(["--model", &format!("path={}:name=quality_v1", self.model)])
                .args(["--threads", "2", "--quiet", "--csv", "--output"])
                .arg(&csv),
        )?;
        let result = scores(BufReader::new(File::open(&csv)?), frames)?;
        fs::remove_file(csv)?;
        Ok(result)
    }

    pub(super) fn run(&self, raw: &Path, frames: usize, recipe: Recipe, dir: &Path) -> Result<Trial> {
        let format = if self.depth == 8 { "yuv420p" } else { "yuv420p10le" };
        let size = format!("{}x{}", self.width, self.height);
        let strict = format!("+{format}");
        let movie = dir.join("encoded.mp4");
        let decoded = dir.join("decoded.yuv");
        let base = ["-nostdin", "-v", "error", "-xerror", "-n"];
        let start = Instant::now();
        execute(
            Command::new("ffmpeg")
                .args(base)
                .args(["-f", "rawvideo", "-pixel_format", format, "-video_size", &size, "-framerate", &self.fps.to_string(), "-i"])
                .arg(raw)
                .args(["-an", "-c:v", "libsvtav1", "-pix_fmt", &strict, "-preset", &recipe.preset.to_string(), "-crf", &recipe.crf.to_string()])
                .args(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv", "-fps_mode", "passthrough"])
                .arg(&movie),
        )?;
        let encode = start.elapsed();
        let bytes = movie.metadata()?.len();
        execute(
            Command::new("ffmpeg")
                .args(base)
                .arg("-i")
                .arg(&movie)
                .args(["-map", "0:v:0", "-an", "-fps_mode", "passthrough", "-pix_fmt", &strict, "-f", "rawvideo"])
                .arg(&decoded),
        )?;
        let frames = self.score(raw, &decoded, frames, dir)?;
        Ok(Trial { frames, encode, bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::scores;

    #[test]
    fn accepts_only_the_named_metric_with_complete_presentation_indices() {
        let good = "Frame,vmaf,quality_v1,\n0,100,98,\n1,99,88,\n";
        assert_eq!(scores(good.as_bytes(), 2).unwrap(), [98.0, 88.0]);
        for bad in [good.replace("quality_v1", "vmaf"), good.replace("1,99", "0,99"), good.replace("88", "NaN"), good.replace("vmaf", "quality_v1")] {
            assert!(scores(bad.as_bytes(), 2).is_err());
        }
        assert!(scores(good.as_bytes(), 1).is_err());
        assert!(scores(good.as_bytes(), 3).is_err());
    }
}
