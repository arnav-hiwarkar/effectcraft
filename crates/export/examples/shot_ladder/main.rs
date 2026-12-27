//! Native, offline AV1 experiment. See docs/tessera/shot-ladder.md.
//! Never hand independent sequences to a continuous MP4 or WebM writer.
mod reuse;
mod verify;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use effectcraft_export::jnd::Class;
use effectcraft_export::shot::ladder::{Guard, Segment, Setting, Trial, select};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const GUARD: Guard = Guard { max_loss: 500, max_jump: 250, edge_frames: 4, max_qp_step: 4, max_denom_step: 4, switch_penalty_bytes: 256 };

struct Format {
    w: usize,
    h: usize,
    fps: (u32, u32),
    depth: u8,
}

impl Format {
    fn pixel_format(&self) -> &'static str {
        if self.depth == 8 { "yuv420p" } else { "yuv420p10le" }
    }

    fn frame_bytes(&self) -> usize {
        self.w * self.h * 3 / 2 * if self.depth == 8 { 1 } else { 2 }
    }

    fn validate(&self) -> Result<()> {
        let (n, d) = self.fps;
        if !(64..=8192).contains(&self.w)
            || !(64..=4320).contains(&self.h)
            || !self.w.is_multiple_of(2)
            || !self.h.is_multiple_of(2)
            || !matches!(self.depth, 8 | 10)
            || n == 0
            || d == 0
            || n > 1_000_000
            || d > 1_000_000
            || n > 240 * d
        {
            return Err("expected even SDR I420, 64x64 to 8192x4320, 8 or 10 bits and a positive rate up to 240 fps".into());
        }
        Ok(())
    }

    fn encode(&self, source: &Path, output: &Path, setting: Setting) -> Result<()> {
        let Setting { qp, denom } = setting;
        let mode = u8::from(denom != 8);
        // Never resize the raw input to the coded width. The encoder needs
        // the original display dimensions to signal normative upscaling.
        let params = format!("rc=0:aq-mode=0:superres-mode={mode}:superres-denom={denom}:superres-kf-denom={denom}");
        let status = ffmpeg()
            .args(["-v", "error", "-f", "rawvideo", "-pixel_format", self.pixel_format(), "-video_size"])
            .arg(format!("{}x{}", self.w, self.h))
            .arg("-framerate")
            .arg(format!("{}/{}", self.fps.0, self.fps.1))
            .arg("-i")
            .arg(source)
            .args(["-an", "-fps_mode", "passthrough", "-c:v", "libsvtav1", "-preset", "8", "-qp"])
            .arg(qp.to_string())
            .arg("-svtav1-params")
            .arg(params)
            .args(["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-f", "ivf"])
            .arg(output)
            .status()?;
        if !status.success() {
            return Err(format!("AV1 encode failed for {setting:?}").into());
        }
        Ok(())
    }

    fn decode(&self, input: &Path, output: &Path, frames: u64) -> Result<()> {
        let status = ffmpeg()
            .args(["-v", "error", "-f", "ivf", "-c:v", "libdav1d", "-i"])
            .arg(input)
            .args(["-fps_mode", "passthrough", "-noautoscale", "-pix_fmt"])
            .arg(format!("+{}", self.pixel_format()))
            .args(["-f", "rawvideo"])
            .arg(output)
            .status()?;
        if !status.success() || output.metadata()?.len() != frames * self.frame_bytes() as u64 {
            return Err("independent AV1 decode failed or changed frame count, geometry or depth".into());
        }
        Ok(())
    }
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-nostdin", "-nostats", "-xerror", "-n"]).stdin(Stdio::null());
    command
}

fn partition(path: &Path, frames: u64) -> Result<Vec<Segment>> {
    let mut segments = Vec::new();
    let mut start = 0;
    if path.metadata()?.len() > 128 * 1024 {
        return Err("shot list too large".into());
    }
    for line in fs::read_to_string(path)?.lines() {
        let mut fields = line.split_whitespace();
        let end = fields.next().ok_or("missing exclusive shot end")?.parse::<u64>()?;
        let class = match fields.next() {
            Some("blur") => Class::Blur,
            Some("background") => Class::Background,
            Some("protected") => Class::Unknown,
            _ => return Err("expected blur, background or protected".into()),
        };
        if fields.next().is_some() || segments.len() >= 4096 || end <= start || end > frames {
            return Err("invalid shot list or too many shots".into());
        }
        segments.push(Segment { frames: start..end, class, trials: vec![] });
        start = end;
    }
    if start != frames {
        return Err("shot list does not cover the source".into());
    }
    Ok(segments)
}

fn candidate(dir: &Path, segment: usize, trial: usize) -> PathBuf {
    dir.join(format!("s{segment}-t{trial}.ivf"))
}

fn measure(dir: &Path, fmt: &Format, raw: &Path, index: usize, segment: &mut Segment, qp: u8) -> Result<()> {
    let decoded = dir.join("trial.yuv");
    let count = segment.frames.end - segment.frames.start;
    for denom in [8, 10, 12, 14, 16] {
        for quantizer in [qp, qp + 4] {
            let setting = Setting { qp: quantizer, denom };
            let path = candidate(dir, index, segment.trials.len());
            let start = Instant::now();
            fmt.encode(raw, &path, setting)?;
            let elapsed = start.elapsed();
            verify::signaling(&path, setting, count)?;
            fmt.decode(&path, &decoded, count)?;
            let errors = verify::errors(fmt, raw, &decoded, count)?;
            fs::remove_file(&decoded)?;
            let bytes = path.metadata()?.len();
            eprintln!("trial shot={index} qp={quantizer} denom={denom} bytes={bytes} encode_us={}", elapsed.as_micros());
            segment.trials.push(Trial { setting, bytes, errors });
            if segment.class == Class::Unknown {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let start = Instant::now();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [input, w, h, num, den, depth, cuts, qp, output] = args.as_slice() else {
        return Err("shot_ladder INPUT.yuv WIDTH HEIGHT FPS_NUM FPS_DEN DEPTH SHOTS.txt BASE_QP NEW.ivf".into());
    };
    let fmt = Format { w: w.parse()?, h: h.parse()?, fps: (num.parse()?, den.parse()?), depth: depth.parse()? };
    fmt.validate()?;
    let qp: u8 = qp.parse()?;
    let output = Path::new(output);
    if !(1..=59).contains(&qp) || output.try_exists()? {
        return Err("need base QP 1..59 and a fresh output path".into());
    }
    let mut source = File::open(input)?;
    let meta = source.metadata()?;
    let frames = meta.len() / fmt.frame_bytes() as u64;
    if !meta.is_file() || !(1..=262_144).contains(&frames) || !meta.len().is_multiple_of(fmt.frame_bytes() as u64) {
        return Err("need a regular file with 1..262144 complete input pictures".into());
    }
    let mut segments = partition(Path::new(cuts), frames)?;
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let staging = tempfile::tempdir_in(parent.canonicalize()?)?;
    let dir = staging.path();
    let budget = match std::env::var("EFFECTCRAFT_SHOT_REUSE").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0") => 0,
        Ok("1") => 1 << 30,
        _ => return Err("EFFECTCRAFT_SHOT_REUSE must be 0 or 1".into()),
    };
    let owners = reuse::sweep(dir, &mut source, fmt.frame_bytes() as u64, &mut segments, budget, |raw, index, shot| measure(dir, &fmt, raw, index, shot, qp))?;
    let plan = select(frames, &segments, GUARD)?;
    let joined = dir.join("joined.ivf");
    verify::join(dir, &fmt, &segments, &owners, &plan.trials, frames, &joined)?;
    let bytes = joined.metadata()?.len();
    let control = plan.control_bytes - 32 * (segments.len() as u128 - 1);
    let selected = plan.bytes - 32 * (segments.len() as u128 - 1);
    if u128::from(bytes) != selected || selected > control {
        return Err("joined size differs from the selection or exceeds the uniform control".into());
    }
    // Same-filesystem, no-clobber publication after the final decode.
    fs::hard_link(&joined, output)?;
    if let Err(error) = staging.close() {
        eprintln!("published output, temporary file cleanup failed: {error}");
    }
    eprintln!("published frames={frames} bytes={bytes} uniform_bytes={control} switches={} total_ms={}", plan.switches, start.elapsed().as_millis());
    Ok(())
}
