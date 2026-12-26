//! Compare identical image sequence exports in fresh processes with
//! EFFECTCRAFT_SEQUENCE_PARALLEL=0 and =1. The device is modelled on CPU.
//! Usage: sequence_probe <new directory> <mode> [moving|fixed|cut|opaque|grain|heavy] [4k]
//! Fixed and cut keep a 10-bit matte under moving colour. Cut changes only
//! the last coverage sample in a single frame to catch inexact reuse.
use std::sync::Mutex;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{Channels, OutputFormat, OutputModule, RenderSettings, StillBitDepth, TimeSpan};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_project::{BitDepth, Comp, ItemId, ItemKind, Project};
use effectcraft_raster::Image;
use effectcraft_render::{Accelerator, Backend, NoFootage, Renderer};
use effectcraft_time::{FrameRate, Tick};

const RATE: FrameRate = FrameRate::FPS_25;

/// An original, deterministic moving gradient with sharp edges, 10-bit
/// coverage and over-range colour. No delays or cached source frames.
struct Generator {
    size: (u32, u32),
    scene: String,
}

impl Accelerator for Generator {
    fn name(&self) -> String {
        "CPU sequence generator".into()
    }

    fn comp_frame(&self, _: &Renderer, _: ItemId, t: Tick) -> Option<Image> {
        let k = RATE.frame_at(t) as usize;
        let mut image = Image::new(self.size.0, self.size.1);
        for (y, row) in image.data.chunks_exact_mut(self.size.0 as usize).enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                let phase = x + k * 17;
                let code = match self.scene.as_str() {
                    "opaque" => 1023,
                    "fixed" | "cut" => (x + y * 3) % 1024,
                    "grain" => ((phase + y * 641) as u32).wrapping_mul(0x9e37_79b9).rotate_left(11) as usize % 1024,
                    _ => (phase + y * 3) % 1024,
                };
                let mut a = code as f32 / 1023.0;
                if self.scene == "heavy" {
                    for _ in 0..16 {
                        a = (a * 3.7).sin().abs();
                    }
                }
                let red = if phase % 128 < 20 { 1.8 } else { 0.25 };
                *pixel = [red * a, a * (y % 256) as f32 / 255.0, a * a, a];
            }
        }
        if self.scene == "cut" && k == 6 {
            image.data.last_mut()?[3] = 0.0;
        }
        Some(image)
    }

    fn supports_effect(&self, _: &str) -> bool {
        false
    }

    fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
        None
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().ok_or("missing new directory")?);
    let mode = args.next().ok_or("missing mode")?;
    let scene = args.next().unwrap_or_else(|| "moving".into());
    if !matches!(scene.as_str(), "moving" | "fixed" | "cut" | "opaque" | "grain" | "heavy") {
        return Err("invalid scene".into());
    }
    let (size, frames) = match args.next().as_deref() {
        Some("4k") => ((3840, 2160), 4),
        None => ((641, 359), if scene == "fixed" || scene == "opaque" { 24 } else { 8 }),
        _ => return Err("expected 4k or no size argument".into()),
    };
    let (format, channels, extension) = match mode.as_str() {
        "rgb" => (OutputFormat::PngSequence, Channels::Rgb, "png"),
        "matte" | "matte16" => (OutputFormat::PngSequence, Channels::Alpha, "png"),
        "deep" => (OutputFormat::PngSequence, Channels::Rgba, "png"),
        "exr" => (OutputFormat::ExrSequence, Channels::Rgba, "exr"),
        "exr-matte" => (OutputFormat::ExrSequence, Channels::Alpha, "exr"),
        "tga" => (OutputFormat::TargaSequence, Channels::Rgba, "tga"),
        "tga-rgb" => (OutputFormat::TargaSequence, Channels::Rgb, "tga"),
        "tga-matte" => (OutputFormat::TargaSequence, Channels::Alpha, "tga"),
        _ => return Err("invalid output mode".into()),
    };
    std::fs::create_dir(&dir)?;
    let path = dir.join(format!("frame_[####].{extension}")).to_string_lossy().into_owned();
    let mut project = Project::default();
    project.settings.gpu_acceleration = true;
    project.settings.bit_depth = BitDepth::Bpc32;
    let comp = Comp::new(size.0, size.1, RATE, RATE.tick_of(frames));
    let id = project.add_item("Sequence", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let renderer = Mutex::new(Some(Backend::Gpu));
    let mut output = OutputModule { channels, ..OutputModule::for_format(format) };
    if mode == "deep" || mode == "matte16" {
        output.still_bit_depth = StillBitDepth::Bpc16;
    }
    let job = Job {
        project: &project,
        comp: id,
        output: &output,
        footage: &NoFootage,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        expr: None,
        accel: Some(&Generator { size, scene }),
        path: &path,
        sink: None,
        nested_switches: true,
        options: JobOptions { renderer: Some(&renderer), gpu_frames: Some(1), ..Default::default() },
    };
    let report = export(&job, &mut |_| true)?;
    let timing = report.timing;
    println!("{mode} {} {} {:.9} {}", report.frames, report.bytes, timing.wall_seconds, timing.encoder);
    Ok(())
}
