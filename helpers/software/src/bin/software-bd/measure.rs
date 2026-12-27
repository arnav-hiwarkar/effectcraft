//! Offline measurements of independently decoded limited-range BT.709 I420 pairs.
mod holds;
mod timeline;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;

use holds::{Holds, psnr};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Source {
    width: u32,
    height: u32,
    frames: u32,
    reference: PathBuf,
}

impl Source {
    pub fn new(width: &str, height: &str, frames: &str, reference: &str) -> Result<Self, &'static str> {
        let number = |s: &str| s.parse::<u32>().ok().filter(|&v| v > 0).ok_or("expected positive dimensions and frame count");
        let (width, height, frames) = (number(width)?, number(height)?, number(frames)?);
        if width % 2 != 0 || height % 2 != 0 {
            return Err("odd I420 geometry");
        }
        Ok(Self { width, height, frames, reference: reference.into() })
    }

    pub fn is_uhd(&self) -> bool {
        (self.width, self.height) == (3840, 2160)
    }

    pub(super) fn sizes(&self) -> io::Result<([u64; 3], u64)> {
        let y = u64::from(self.width) * u64::from(self.height);
        let total = y.checked_add(y / 2).and_then(|n| n.checked_mul(self.frames.into())).ok_or_else(|| invalid("clip too large"))?;
        Ok(([y, y / 4, y / 4], total))
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn vmaf(csv: impl BufRead, frames: u32) -> io::Result<f64> {
    let mut sum = 0.0;
    read_vmaf(csv, frames, "vmaf", |value| sum += value)?;
    Ok(sum / f64::from(frames))
}

pub(super) fn read_vmaf(csv: impl BufRead, frames: u32, model: &str, mut consume: impl FnMut(f64)) -> io::Result<()> {
    let mut lines = csv.lines();
    let header = lines.next().ok_or_else(|| invalid("empty VMAF log"))??;
    let mut columns = header.split(',').enumerate().filter(|(_, name)| name.trim() == model);
    let (col, _) = columns.next().ok_or_else(|| invalid("missing requested VMAF model column"))?;
    if col == 0 || columns.next().is_some() {
        return Err(invalid("ambiguous VMAF model column"));
    }
    for frame in 0..frames {
        let line = lines.next().ok_or_else(|| invalid("short VMAF log"))??;
        if line.split(',').next().map(str::trim).and_then(|s| s.parse::<u32>().ok()) != Some(frame) {
            return Err(invalid("misaligned VMAF frame"));
        }
        let value = line.split(',').nth(col).and_then(|s| s.trim().parse::<f64>().ok()).filter(|x| (0.0..=100.0).contains(x));
        consume(value.ok_or_else(|| invalid("invalid VMAF score"))?);
    }
    if lines.next().is_some() {
        return Err(invalid("long VMAF log"));
    }
    Ok(())
}

fn ssimulacra2(dir: &Path, frames: u32, holds: &Holds) -> io::Result<f64> {
    let pairs = holds.pairs(frames);
    for prefix in ["ref", "dist"] {
        if dir.join(format!("{prefix}-{}.png", u64::from(pairs) + 1)).try_exists()? {
            return Err(invalid("unexpected extra PNG after frame selection"));
        }
    }
    let mean = holds.mean(frames, |i| {
        let output = Command::new("ssimulacra2").current_dir(dir).args([format!("ref-{i}.png"), format!("dist-{i}.png")]).output()?;
        if !output.status.success() {
            return Err(invalid("ssimulacra2 failed"));
        }
        let value = std::str::from_utf8(&output.stdout).ok().and_then(|s| s.trim().parse::<f64>().ok());
        value.filter(|x| x.is_finite() && *x <= 100.0).ok_or_else(|| invalid("invalid SSIMULACRA2 score"))
    })?;
    println!("spatial PNG pairs scored {pairs}/{frames}");
    Ok(mean)
}

fn perceptual(source: &Source, reference: &Path, decoded: &Path, dir: &Path, holds: &Holds) -> io::Result<[f64; 2]> {
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.current_dir(dir).args(["-nostdin", "-v", "error", "-xerror"]);
    let size = format!("{}x{}", source.width, source.height);
    for path in [decoded, reference] {
        ffmpeg.args(["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", &size, "-i"]).arg(path);
    }
    // Split before RGB conversion so VMAF reads the original code values.
    let rgb =
        "colorspace=iall=bt709:irange=tv:all=bt709:trc=iec61966-2-1:range=tv:format=yuv444p,scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24";
    let select = holds.filter();
    let graph = format!(
        "[0:v]split[d][dp];[1:v]split[r][rp];[d][r]libvmaf=model=version=vmaf_v0.6.1:log_fmt=csv:log_path=scores.csv[v];[dp]{select}{rgb}[dist];[rp]{select}{rgb}[ref]"
    );
    ffmpeg.args(["-filter_complex", &graph, "-map", "[v]", "-f", "null", "-"]);
    for (label, file) in [("[dist]", "dist-%d.png"), ("[ref]", "ref-%d.png")] {
        ffmpeg.args(["-map", label, "-fps_mode", "passthrough", "-threads", "1", file]);
    }
    if !ffmpeg.status()?.success() {
        return Err(invalid("ffmpeg failed, check libvmaf and colour conversion support"));
    }
    Ok([vmaf(BufReader::new(File::open(dir.join("scores.csv"))?), source.frames)?, ssimulacra2(dir, source.frames, holds)?])
}

pub(super) fn planes(source: &Source, decoded: &str) -> io::Result<[f64; 3]> {
    Ok(pooled(source, decoded)?.2)
}

fn pooled(source: &Source, distorted: &str) -> io::Result<(PathBuf, PathBuf, [f64; 3], Holds)> {
    let reference = source.reference.canonicalize()?;
    let decoded = Path::new(distorted).canonicalize()?;
    let (sizes, total) = source.sizes()?;
    for path in [&reference, &decoded] {
        let metadata = path.metadata()?;
        if !metadata.is_file() || metadata.len() != total {
            return Err(invalid("wrong I420 length or non-file input"));
        }
    }
    let (planes, holds) = psnr(File::open(&reference)?, File::open(&decoded)?, sizes, source.frames)?;
    Ok((reference, decoded, planes, holds))
}

fn with_scratch<T>(run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let dir = std::env::temp_dir().join(format!("software-bd-{}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    let result = run(&dir);
    fs::remove_dir_all(dir)?;
    result
}

/// Installation evidence uses every native I420 picture, including holds.
/// The caller supplies the trusted executable separately from the data rows.
pub(super) fn hardware(source: &Source, distorted: &str, ffmpeg: &Path) -> Result<Vec<f64>, &'static str> {
    with_scratch(|dir| {
        let (reference, decoded, planes, _) = pooled(source, distorted)?;
        let size = format!("{}x{}", source.width, source.height);
        let mut cmd = Command::new(ffmpeg);
        cmd.current_dir(dir).args(["-nostdin", "-v", "error", "-xerror"]);
        for path in [decoded, reference] {
            cmd.args(["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", &size, "-i"]).arg(path);
        }
        let graph = "[0:v][1:v]libvmaf=model=version=vmaf_v0.6.1:log_fmt=csv:log_path=scores.csv:shortest=1:repeatlast=0[v]";
        if !cmd.args(["-filter_complex", graph, "-map", "[v]", "-f", "null", "-"]).status()?.success() {
            return Err(invalid("hardware comparison requires FFmpeg with libvmaf"));
        }
        let score = vmaf(BufReader::new(File::open(dir.join("scores.csv"))?), source.frames)?;
        Ok(vec![planes[0], planes[1], planes[2], score])
    })
    .map_err(|why| {
        eprintln!("measurement failed: {why}");
        "could not score hardware comparison"
    })
}

fn measure(source: &Source, distorted: &str) -> io::Result<Vec<f64>> {
    timeline::verify(source, Path::new(distorted))?;
    let (reference, decoded, planes, holds) = pooled(source, distorted)?;
    let result = with_scratch(|dir| perceptual(source, &reference, &decoded, dir, &holds))?;
    Ok([planes.as_slice(), &result].concat())
}

pub(super) fn score(source: &Source, distorted: &str) -> Result<Vec<f64>, &'static str> {
    measure(source, distorted).map_err(|why| {
        eprintln!("measurement failed: {why}");
        "could not score decoded pair"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_i420_error_includes_every_frame_and_keeps_chroma_separate() {
        // Two original 2x2 frames. Mean square errors are 5, 4, and 16.
        let source = [80u8; 12];
        let decoded = [81, 81, 81, 81, 82, 84, 83, 83, 83, 83, 82, 84];
        let (scores, _) = psnr(&source[..], &decoded[..], [4, 1, 1], 2).unwrap();
        for (actual, expected) in scores.into_iter().zip([41.141103565318915, 42.11020369539948, 36.08960378211985]) {
            assert!((actual - expected).abs() < 1e-10);
        }
        assert!(psnr(&source[..], &decoded[..11], [4, 1, 1], 2).is_err());
        assert!(psnr(&source[..], &source[..], [4, 1, 1], 2).is_err());
    }

    #[test]
    fn vmaf_uses_named_column_and_demands_every_index_once() {
        let csv = "Frame,other,vmaf,\n0,7,82.5,\n1,3,92.5,\n";
        assert_eq!(vmaf(csv.as_bytes(), 2).unwrap(), 87.5);
        for bad in [csv.replace("1,3", "0,3"), csv.replace("92.5", "NaN"), csv.replace("82.5", "101"), csv.replace("vmaf", "wrong")] {
            assert!(vmaf(bad.as_bytes(), 2).is_err());
        }
        assert!(vmaf(csv.as_bytes(), 1).is_err());
        assert!(vmaf(csv.as_bytes(), 3).is_err());
    }
}
