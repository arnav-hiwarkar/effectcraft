//! Re-score completed files outside the export timer, with or without a raw movie on disk.
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use super::{Clip, Result};
use crate::measure::{Source, read_vmaf};

pub(super) struct Movie {
    pub payload: u64,
    pub scores: Vec<f64>,
}

fn field<'a>(line: &'a str, key: &str) -> Result<&'a str> {
    let mut values = line.split('|').filter_map(|s| s.split_once('=')).filter(|(k, _)| *k == key);
    let (_, value) = values.next().ok_or_else(|| format!("missing {key}"))?;
    if line.starts_with("stream|") && values.next().is_some() {
        return Err(format!("duplicate stream {key}").into());
    }
    Ok(value)
}

// ffprobe emits frames in presentation order, including for the CPU H.264
// stream with B frames. Never compare by packet order or by rounded seconds.
fn payload(clip: &Clip<'_>, text: &str) -> Result<u64> {
    let mut streams = text.lines().filter(|s| s.starts_with("stream|"));
    let stream = streams.next().ok_or("missing video stream")?;
    if streams.next().is_some()
        || field(stream, "codec_name")? != clip.codec
        || !matches!((clip.codec, field(stream, "profile")?), ("h264", "High") | ("hevc", "Main"))
    {
        return Err("expected one AVC High or HEVC Main video stream matching the requested codec".into());
    }
    let (num, den) = field(stream, "time_base")?.split_once('/').ok_or("missing time base")?;
    let (num, den) = (num.parse::<u32>()?, den.parse::<u32>()?);
    let (fps, scale) = match field(stream, "avg_frame_rate")? {
        "24/1" => (24, 1),
        "25/1" => (25, 1),
        "30/1" => (30, 1),
        "24000/1001" => (24000, 1001),
        "30000/1001" => (30000, 1001),
        _ => return Err("unsupported cadence for standard SDR model".into()),
    };
    if num == 0 || den == 0 || clip.fps != field(stream, "avg_frame_rate")? {
        return Err("unexpected frame rate or time base".into());
    }
    let mut bytes = 0_u64;
    let mut frames = text.lines().filter(|s| s.starts_with("frame|"));
    for i in 0..clip.frames {
        let line = frames.next().ok_or("short decode")?;
        let pts = field(line, "pts")?.parse::<i64>()?;
        let duration = field(line, "duration").or_else(|_| field(line, "pkt_duration"))?.parse::<u32>()?;
        let size = field(line, "pkt_size")?.parse::<u64>()?;
        if (field(line, "width")?.parse::<u32>()?, field(line, "height")?.parse::<u32>()?) != clip.geometry()
            || field(line, "pix_fmt")? != "yuv420p"
            || field(line, "color_range")? != "tv"
            || field(line, "color_space")? != "bt709"
            || field(line, "color_transfer")? != "bt709"
            || field(line, "color_primaries")? != "bt709"
            || u128::from(duration) * u128::from(num) * fps != u128::from(den) * scale
            || i128::from(pts) != i128::from(i) * i128::from(duration)
            || size == 0
        {
            return Err(format!("frame {i} has unexpected geometry, colour, timing or size").into());
        }
        bytes = bytes.checked_add(size).ok_or("video byte count overflow")?;
    }
    if frames.next().is_some() {
        return Err("long decode".into());
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backend {
    Staged,
    Filter,
    Parity,
}

fn require_parity(staged: &[f64], filtered: &[f64]) -> Result<()> {
    if staged.len() != filtered.len() || staged.is_empty() {
        return Err("different or empty VMAF timelines".into());
    }
    for (i, (a, b)) in staged.iter().zip(filtered).enumerate() {
        if a != b {
            return Err(format!("VMAF v1 mismatch at frame {i}: staged={a} filter={b}").into());
        }
    }
    Ok(())
}

pub(super) struct Session {
    backend: Backend,
    dir: PathBuf,
    reference: PathBuf,
    bytes: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            eprintln!("could not remove {}: {e}", self.dir.display());
        }
    }
}

impl Session {
    pub(super) fn new(models: &Path, clip: &Clip<'_>, backend: Backend) -> Result<Self> {
        let (w, h) = clip.geometry();
        let source = Source::new(&w.to_string(), &h.to_string(), &clip.frames.to_string(), clip.reference)?;
        let (_, bytes) = source.sizes()?;
        let reference = Path::new(clip.reference).canonicalize()?;
        if !reference.is_file() || reference.metadata()?.len() != bytes {
            return Err("wrong length or missing reference I420".into());
        }
        let filename = if source.is_uhd() { "vmaf_v1.0.16_1d5h_2160.json" } else { "vmaf_v1.0.16_3d0h.json" };
        let path = models.join(filename).canonicalize()?;
        if !path.is_file() {
            return Err("expected a regular VMAF model file".into());
        }
        let dir = std::env::temp_dir().join(format!("software-vt-v1-{}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        println!("model={filename} geometry={w}x{h} frames={} fps={}", clip.frames, clip.fps);
        let session = Self { backend, dir, reference, bytes };
        // Both scorers see one snapshot. A fixed relative name keeps the
        // operator's path out of the filter graph and CLI model syntax.
        fs::copy(path, session.dir.join("v1.json"))?;
        Ok(session)
    }

    pub(super) fn score(&self, clip: &Clip<'_>, path: &Path) -> Result<Movie> {
        let path = path.canonicalize()?;
        if !path.is_file() || path == self.reference {
            return Err("expected a separate regular movie file".into());
        }
        let entries = concat!(
            "stream=codec_name,profile,time_base,avg_frame_rate:",
            "frame=pts,duration,pkt_duration,pkt_size,width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries"
        );
        let start = Instant::now();
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v", "-show_entries", entries, "-of", "compact=p=1:nk=0"])
            .arg(&path)
            .output()?;
        if !probe.status.success() || !probe.stderr.is_empty() {
            return Err(format!("ffprobe failed on {}: {}", path.display(), String::from_utf8_lossy(&probe.stderr)).into());
        }
        let payload = payload(clip, std::str::from_utf8(&probe.stdout)?)?;
        // Release the per-frame metadata before starting either metric.
        drop(probe);
        let probe_us = start.elapsed().as_micros();
        let scores = match self.backend {
            Backend::Staged => self.staged(clip, &path)?,
            Backend::Filter => self.filtered(clip, &path)?,
            Backend::Parity => {
                let staged = self.staged(clip, &path)?;
                let filtered = self.filtered(clip, &path)?;
                require_parity(&staged, &filtered)?;
                println!("VMAF parity confirmed for {} frame scores at CSV precision", staged.len());
                filtered
            }
        };
        println!("scoring probe_us={probe_us} total_us={}", start.elapsed().as_micros());
        Ok(Movie { payload, scores })
    }

    fn read_scores(&self, frames: u32) -> Result<Vec<f64>> {
        let csv = self.dir.join("scores.csv");
        let mut scores = Vec::new();
        read_vmaf(BufReader::new(File::open(&csv)?), frames, "vt_v1", |s| scores.push(s))?;
        // No subsequent run, including the parity path, can consume this output.
        fs::remove_file(csv)?;
        Ok(scores)
    }

    fn staged(&self, clip: &Clip<'_>, path: &Path) -> Result<Vec<f64>> {
        let start = Instant::now();
        let raw = self.dir.join("decoded.yuv");
        let decoded = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-noautorotate", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-pix_fmt", "+yuv420p", "-f", "rawvideo"])
            .arg(&raw)
            .status()?;
        if !decoded.success() || raw.metadata()?.len() != self.bytes {
            return Err("failed native I420 decode or wrong frame count".into());
        }
        let (w, h) = clip.geometry();
        let scored = Command::new("vmaf")
            .current_dir(&self.dir)
            .arg("--reference")
            .arg(&self.reference)
            .args(["--distorted", "decoded.yuv"])
            .args(["--width", &w.to_string(), "--height", &h.to_string(), "--pixel_format", "420", "--bitdepth", "8"])
            .args(["--model", "path=v1.json:name=vt_v1", "--csv", "--output", "scores.csv"])
            .status()?;
        if !scored.success() {
            return Err("vmaf failed with the selected v1 model".into());
        }
        let scores = self.read_scores(clip.frames)?;
        fs::remove_file(raw)?;
        println!("staged decode_score_us={} raw_file_bytes={}", start.elapsed().as_micros(), self.bytes);
        Ok(scores)
    }

    fn filtered(&self, clip: &Clip<'_>, path: &Path) -> Result<Vec<f64>> {
        let start = Instant::now();
        let (w, h) = clip.geometry();
        // Both clocks already start at zero and were checked at exact rational
        // cadence. Use one time base for framesync without retiming pictures.
        // The doubled backslash passes a literal colon to the model parser.
        const GRAPH: &str = concat!(
            "[0:v:0]settb=AVTB[dist];[1:v:0]settb=AVTB[ref];",
            r"[dist][ref]libvmaf=model=path=v1.json\\:name=vt_v1:",
            "log_fmt=csv:log_path=scores.csv:shortest=1:repeatlast=0[v]"
        );
        let status = Command::new("ffmpeg")
            .current_dir(&self.dir)
            .args(["-nostdin", "-v", "error", "-xerror", "-noauto_conversion_filters", "-noautorotate", "-i"])
            .arg(path)
            .args(["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", &format!("{w}x{h}"), "-framerate", clip.fps, "-i"])
            .arg(&self.reference)
            .args(["-filter_complex", GRAPH, "-map", "[v]", "-fps_mode", "passthrough", "-pix_fmt", "+yuv420p", "-f", "null", "-"])
            .status()?;
        if !status.success() {
            return Err("direct VMAF v1 scoring failed, check FFmpeg libvmaf support and model compatibility".into());
        }
        let scores = self.read_scores(clip.frames)?;
        println!("filter decode_score_us={} raw_file_bytes=0", start.elapsed().as_micros());
        Ok(scores)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_sizes_require_a_complete_native_presentation_timeline() {
        let clip = Clip { scene: "title4k", codec: "hevc", frames: 2, fps: "30000/1001", reference: "r.yuv" };
        let frame = "duration=1001|width=3840|height=2160|pix_fmt=yuv420p|color_range=tv|color_space=bt709|color_transfer=bt709|color_primaries=bt709";
        let log = format!(
            "frame|pts=0|pkt_size=500|{frame}\nframe|pts=1001|pkt_size=250|{frame}\nstream|codec_name=hevc|profile=Main|avg_frame_rate=30000/1001|time_base=1/30000\n"
        );
        assert_eq!(payload(&clip, &log).unwrap(), 750);
        let avc = Clip { codec: "h264", ..clip };
        let high = log.replace("hevc|profile=Main", "h264|profile=High");
        assert_eq!(payload(&avc, &high).unwrap(), 750);
        assert!(payload(&avc, &high.replace("High", "Main")).is_err());
        for bad in [
            log.replace("profile=Main|", ""),
            log.replace("Main", "Main 10"),
            log.replace("Main", "Main|profile=High"),
            log.replace("hevc", "hevc|codec_name=h264"),
            log.replace("pts=1001", "pts=0"),
            log.replace("1001|width", "1000|width"),
            log.replace("3840", "1920"),
            log.replace("yuv420p", "yuv420p10le"),
            log.replace("tv", "pc"),
            log.replace("hevc", "h264"),
            log.replacen("frame|", "missing|", 1),
            format!("{log}frame|pts=2002|pkt_size=300|{frame}"),
        ] {
            assert!(payload(&clip, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parity_rejects_a_shifted_pulse_even_when_the_pooled_scores_match() {
        let mut staged = [99.0; 40];
        staged[10] = 63.0;
        let mut shifted = staged;
        shifted.swap(10, 11);
        require_parity(&staged, &staged).unwrap();
        assert!(require_parity(&staged, &shifted).is_err());
        assert!(require_parity(&staged, &staged[..39]).is_err());
        assert!(require_parity(&[], &[]).is_err());
        shifted = staged;
        shifted[39] -= 0.000001;
        assert!(require_parity(&staged, &shifted).is_err());
    }

    #[test]
    fn absent_or_duplicate_model_alias_cannot_substitute_a_default_score() {
        let read = |csv: &str| {
            let mut scores = Vec::new();
            read_vmaf(csv.as_bytes(), 1, "vt_v1", |v| scores.push(v)).map(|()| scores)
        };
        assert_eq!(read("Frame,vmaf,vt_v1,\n0,99,70,\n").unwrap(), [70.0]);
        assert!(read("Frame,vmaf,\n0,99,\n").is_err());
        assert!(read("Frame,vt_v1,vt_v1,\n0,99,70,\n").is_err());
    }
}
