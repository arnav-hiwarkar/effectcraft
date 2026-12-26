//! Export original impulse markers and measure a player's presentation PCM.
//! See docs/tessera/audio2.md for the capture contract and interpretation.

use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use craft_media::isobmff::{FourCc, TrackKind, open};
use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, export};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, build};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::{FrameRate, Tick};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Case {
    format: OutputFormat,
    rate: FrameRate,
    frames: i64,
    hz: u32,
    channels: u8,
}

impl Case {
    fn named(name: &str) -> Result<Self> {
        let base = Self { format: OutputFormat::H264, rate: FrameRate::FPS_29_97, frames: 25, hz: 48_000, channels: 2 };
        Ok(match name {
            "partial" => base,
            "aligned" => Self { rate: FrameRate::new(375, 8), frames: 8, ..base },
            "mono" => Self { channels: 1, hz: 44_100, ..base },
            "hevc" => Self { format: OutputFormat::Hevc, hz: 44_100, ..base },
            "av1" => Self { format: OutputFormat::Av1, ..base },
            "seek" => Self { frames: 180, ..base },
            _ => return Err("expected partial, aligned, mono, hevc, av1 or seek".into()),
        })
    }

    // Compute both endpoints independently. Flooring elapsed time would
    // lose a sample at some fractional starts.
    fn span(&self) -> (i64, i64) {
        let at = |k: i64| k * self.rate.den * i64::from(self.hz) / self.rate.num;
        (at(1), at(self.frames + 1))
    }

    fn make(&self, dir: &Path) -> Result<()> {
        let (start, end) = self.span();
        let markers = Markers { first: start + 512, last: end - 513 };
        let duration = self.rate.tick_of(self.frames + 2);
        let mut project = Project::default();
        let mut comp = Comp::new(64, 48, self.rate, duration);
        let audio = Footage { kind: FootageKind::Audio, has_audio: true, has_video: false, duration, ..Default::default() };
        let item = project.add_item("Markers", Label::Red, None, ItemKind::Footage(audio));
        let layer = build::layer(&mut project, &comp, "Markers", LayerSource::Footage { item }, (0, 0), None);
        comp.layers.push(layer);
        let comp = project.add_item("Timing", Label::Red, None, ItemKind::Comp(comp.into()));
        let time_span = TimeSpan::Custom { start: self.rate.tick_of(1), end: self.rate.tick_of(self.frames + 1) };
        let settings = RenderSettings { time_span, frame_rate: Some(self.rate), ..Default::default() };
        let output = OutputModule {
            audio: AudioOutput::On,
            audio_channels: self.channels,
            audio_sample_rate: self.hz,
            ..OutputModule::for_format(self.format)
        };
        fs::create_dir(dir)?;
        let path = dir.join("markers.mp4");
        let job = Job {
            project: &project,
            footage: &markers,
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &output,
            path: path.to_str().ok_or("expected a UTF-8 output path")?,
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let report = export(&job, &mut |_| true)?;
        if !report.audio || report.frames != self.frames as u64 {
            return Err("incomplete marker export".into());
        }
        let bytes = fs::read(&path)?;
        let movie = open(bytes.as_slice()).map_err(|e| format!("MP4 read failed: {e:?}"))?;
        let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).ok_or("missing AAC track")?;
        let [edit] = audio.edits.as_slice() else { return Err("expected one edit".into()) };
        let count = (end - start) as u64;
        let config = craft_audio::aac::EncoderConfig::cbr(self.hz, usize::from(self.channels), output.aac_target_kbps() * 1000);
        let encoder = craft_audio::aac::Encoder::new(config).map_err(|e| format!("AAC configuration: {e}"))?;
        let delay = u64::from(encoder.priming_samples());
        let unit = craft_audio::aac::FRAME_LEN as u64;
        let packets = (count + delay).div_ceil(unit);
        let roll = audio.sample_groups.iter().find(|g| g.grouping_type == FourCc(*b"roll")).ok_or("missing roll group")?;
        if audio.timescale != self.hz
            || edit.media_rate != 0x10000
            || edit.media_time != delay as i64
            || movie.timescale == 0
            || edit.segment_duration * u64::from(self.hz) != count * u64::from(movie.timescale)
            || audio.samples.len() as u64 != packets
            || audio.samples.iter().any(|s| u64::from(s.duration) != unit)
            || roll.runs != [(packets as u32, 1)]
            || roll.descriptions != [(-1i16).to_be_bytes().to_vec()]
        {
            return Err("AAC timing metadata disagrees with the source".into());
        }
        println!("hz={} channels={} frames={count} priming={delay} padding={} packets={packets}", self.hz, self.channels, packets * unit - delay - count);
        println!("expected_first=512 expected_last={} playback=unmeasured", count - 513);
        Ok(())
    }

    fn score(&self, path: &Path) -> Result<()> {
        let (start, end) = self.span();
        let expected = end - start;
        let width = 4 * usize::from(self.channels);
        let mut raw = Vec::new();
        fs::File::open(path)?.take(8_388_609).read_to_end(&mut raw)?;
        if raw.len() > 8_388_608 || !raw.len().is_multiple_of(width) {
            return Err("expected at most 8 MiB of complete interleaved f32le frames".into());
        }
        let frames = (raw.len() / width) as i64;
        let mut matches = frames == expected;
        println!("expected_frames={expected} captured_frames={frames} length_delta={}", frames - expected);
        for channel in 0..usize::from(self.channels) {
            let mut peaks = [(0.0f32, 0i64); 2];
            for (i, frame) in raw.chunks_exact(width).enumerate() {
                let x = f32::from_le_bytes(frame[channel * 4..channel * 4 + 4].try_into()?);
                if !x.is_finite() {
                    return Err("non-finite capture".into());
                }
                let peak = &mut peaks[usize::from(i as i64 >= expected / 2)];
                if x.abs() > peak.0 {
                    *peak = (x.abs(), i as i64);
                }
            }
            let [(a, first), (b, last)] = peaks;
            let head = first - 512;
            let tail = last - (expected - 513);
            println!("channel={channel} head_delta={head} tail_delta={tail} drift={} peaks={a},{b}", tail - head);
            matches &= head == 0 && tail == 0 && a > b && b > 0.01;
        }
        if !matches {
            return Err("capture differs from the presentation clock or lost a marker".into());
        }
        Ok(())
    }
}

// Equal channels keep the mono fold audible. The weaker tail marker catches
// clipping by a player that rounds the edit down to a whole access unit.
struct Markers {
    first: i64,
    last: i64,
}

impl FootageSource for Markers {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }

    fn audio(&self, _: ItemId, _: &Footage, start: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let from = start.to_units_floor(i64::from(rate));
        let mut samples = vec![0.0; frames * 2];
        for (at, level) in [(self.first, 0.75), (self.last, 0.25)] {
            if let Ok(i) = usize::try_from(at - from)
                && i < frames
            {
                samples[2 * i..2 * i + 2].fill(level);
            }
        }
        Some(samples)
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [action, name, path] = args.as_slice() else { return Err("expected make CASE NEW_DIRECTORY or score CASE FILE.f32le".into()) };
    let case = Case::named(name)?;
    match action.as_str() {
        "make" => case.make(Path::new(path)),
        "score" => case.score(Path::new(path)),
        _ => Err("expected make or score".into()),
    }
}
