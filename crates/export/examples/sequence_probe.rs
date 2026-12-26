//! Compare identical image sequence exports in fresh processes with
//! one feature switched off and on. The generator models a device on CPU.
//! Usage: sequence_probe <new directory> <mode> [scene] [odd|hd|4k] [frames]
//! Compare png, png-libdeflate, jxl and qoi. Default RGBA, optional -rgb or
//! -matte suffix, then optional 16 for deep storage (e.g. jxl-matte16).
//! Generator scenes: moving, fixed, cut, opaque, grain and heavy.
//! Queue scenes: cards, pulse, shuffle, shuffle-cut, shuffle-title, covered,
//! title and footage. These exercise
//! the CPU compositor with shared layer caches and a fresh disk cache.
//! Fixed and cut keep a 10-bit matte under moving colour. Cut changes only
//! the last coverage sample in a single frame to catch inexact reuse.
use std::sync::Mutex;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{Channels, OutputFormat, OutputModule, RenderSettings, StillBitDepth, TimeSpan};
use effectcraft_export::{Job, JobCaches, JobOptions, export};
use effectcraft_keyframe::{Keyframe, TextDoc, Value};
use effectcraft_project::{BitDepth, Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_raster::Image;
use effectcraft_render::{Accelerator, Backend, LayerCache, NoFootage, Renderer, disk_cache::DiskCache};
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

/// The default thirty-one frames exercise ten complete 3-pose periods and one extra
/// frame. A one-frame exception at the very end must defeat the proof.
/// The plate is generated here and decoded by the normal media pool.
fn queue(scene: &str, (w, h): (u32, u32), frames: i64, path: &str, output: &OutputModule) -> Result<effectcraft_export::Report, Box<dyn std::error::Error>> {
    let scratch = tempfile::tempdir()?;
    let layers = LayerCache::new(64 << 20);
    let disk = DiskCache::open(scratch.path().join("cache"), 128 << 20)?;
    let mut project = Project::default();
    project.settings.bit_depth = BitDepth::Bpc8;
    let mut comp = Comp::new(w, h, RATE, RATE.tick_of(frames));
    let size = (w / 4, h / 3);
    let solid = Solid { color: [0.95, 0.3, 0.1], width: size.0, height: size.1, pixel_aspect: 1.0 };
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, size, None);
    card.props.prop_mut("transform/position").ok_or("missing position")?.keys = (0..frames)
        .map(|i| {
            let x = match scene {
                "pulse" | "shuffle-cut" if i + 1 == frames => 0.625,
                "cards" | "pulse" => (i % 3 + 1) as f64 / 4.0,
                "shuffle" | "shuffle-cut" | "shuffle-title" => {
                    // Shift twice, with the second jump beyond the first
                    // classification window in the 100-frame control.
                    let phase = i + i64::from(i >= 47) + i64::from(i >= 67);
                    (phase % 3 + 1) as f64 / 4.0
                }
                _ => 0.2 + 0.6 * i as f64 / (frames - 1).max(1) as f64,
            };
            Keyframe::new(RATE.tick_of(i), Value::Vec3([x * f64::from(w), f64::from(h) * 0.5, 0.0]))
        })
        .collect();
    comp.layers.push(card);
    match scene {
        "title" | "shuffle-title" => {
            let mut layer = build::layer(&mut project, &comp, "Title", LayerSource::Text, (w, h), None);
            let doc = TextDoc { text: "NORTH".into(), size: f64::from(h) * 0.2, ..Default::default() };
            layer.props.prop_mut("text/sourceText").ok_or("missing text")?.value = Value::Text(Box::new(doc));
            layer.props.prop_mut("transform/position").ok_or("missing position")?.value = Value::Vec3([0.15 * f64::from(w), 0.5 * f64::from(h), 0.0]);
            comp.layers.push(layer);
        }
        "covered" | "footage" => {
            let source = if scene == "footage" {
                let file = scratch.path().join("plate.png");
                image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([x as u8, y as u8, (x ^ y) as u8, 255])).save(&file)?;
                let item = project.add_item("Plate", Label::Red, None, ItemKind::Footage(effectcraft_media::probe(&file)?));
                LayerSource::Footage { item }
            } else {
                let solid = Solid { color: [0.1, 0.25, 0.5], width: w, height: h, pixel_aspect: 1.0 };
                let item = project.add_item("Panel", Label::Red, None, ItemKind::Solid(solid));
                LayerSource::Solid { item }
            };
            comp.layers.push(build::layer(&mut project, &comp, "Background", source, (w, h), None));
        }
        _ => {}
    }
    let id = project.add_item("Queue", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let job = Job {
        project: &project,
        comp: id,
        output,
        footage: &effectcraft_media::MediaPool::new(),
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        expr: None,
        accel: None,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions {
            strict_footage: true,
            caches: Some(JobCaches { cpu: &layers, gpu: &layers }),
            kept: Some(disk.as_ref()),
            ..Default::default()
        },
    };
    let report = export(&job, &mut |_| true)?;
    disk.flush();
    Ok(report)
}

fn generated(scene: String, size: (u32, u32), frames: i64, path: &str, output: &OutputModule) -> effectcraft_export::Result<effectcraft_export::Report> {
    let mut project = Project::default();
    project.settings.gpu_acceleration = true;
    project.settings.bit_depth = BitDepth::Bpc32;
    let comp = Comp::new(size.0, size.1, RATE, RATE.tick_of(frames));
    let id = project.add_item("Sequence", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let renderer = Mutex::new(Some(Backend::Gpu));
    let job = Job {
        project: &project,
        comp: id,
        output,
        footage: &NoFootage,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        expr: None,
        accel: Some(&Generator { size, scene }),
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { renderer: Some(&renderer), gpu_frames: Some(1), ..Default::default() },
    };
    export(&job, &mut |_| true)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().ok_or("missing new directory")?);
    let mode = args.next().ok_or("missing mode")?;
    let scene = args.next().unwrap_or_else(|| "moving".into());
    let cpu = matches!(scene.as_str(), "cards" | "pulse" | "shuffle" | "shuffle-cut" | "shuffle-title" | "covered" | "title" | "footage");
    if !cpu && !matches!(scene.as_str(), "moving" | "fixed" | "cut" | "opaque" | "grain" | "heavy") {
        return Err("invalid scene".into());
    }
    let size = match args.next().as_deref() {
        Some("4k") => (3840, 2160),
        Some("hd") => (1920, 1080),
        Some("odd") | None => (641, 359),
        _ => return Err("expected odd, hd or 4k".into()),
    };
    let frames = match args.next() {
        Some(n) => n.parse::<i64>()?,
        None if scene.starts_with("shuffle") => 100,
        None if cpu => 31,
        None if size.0 == 3840 => 4,
        None if scene == "fixed" || scene == "opaque" => 24,
        None => 8,
    };
    if !(1..=4096).contains(&frames) || args.next().is_some() {
        return Err("expected a frame count from 1 to 4096".into());
    }
    let token = mode.strip_suffix("16").unwrap_or(&mode);
    let (format, channels) = match token {
        "rgb" => (OutputFormat::PngSequence, Channels::Rgb),
        "matte" => (OutputFormat::PngSequence, Channels::Alpha),
        "deep" => (OutputFormat::PngSequence, Channels::Rgba),
        base => {
            let (name, channels) = if let Some(name) = base.strip_suffix("-matte") {
                (name, Channels::Alpha)
            } else if let Some(name) = base.strip_suffix("-rgb") {
                (name, Channels::Rgb)
            } else {
                (base, Channels::Rgba)
            };
            let format = OutputFormat::from_name(name).filter(|f| f.is_sequence()).ok_or("invalid output mode")?;
            (format, channels)
        }
    };
    let extension = format.extension();
    let deep = token != mode || mode == "deep";
    if deep && !format.integer_still_depth() {
        return Err("this mode has no 16-bit integer writer".into());
    }
    std::fs::create_dir(&dir)?;
    let path = dir.join(format!("frame_[####].{extension}")).to_string_lossy().into_owned();
    let mut output = OutputModule { channels, ..OutputModule::for_format(format) };
    if deep {
        output.still_bit_depth = StillBitDepth::Bpc16;
    }
    let report = if cpu { queue(&scene, size, frames, &path, &output)? } else { generated(scene, size, frames, &path, &output)? };
    let timing = report.timing;
    println!("{mode} {} {} {:.9} {}", report.frames, report.bytes, timing.wall_seconds, timing.encoder);
    Ok(())
}
